//! Live Rust replacement for `src/col/f2/cube/emit_stream.c`.
//!
//! O(1 key) streaming scope summary emitter (`SiftEmitStream`), parallel merge
//! shard emission (`SiftParShardFooter`), leader stitch helpers, pool
//! stream-and-close, and `sift_key_rec_free`.

use core::ffi::{c_char, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::c_host::{sift_host_colz_available, sift_host_colz_bound, sift_host_lz4_compress};
use crate::f2a_cube_ffi::abi::{
    PG_MAX_ALLOC_SIZE, SEC_SCOPE_DAYBLOCKS, SEC_SCOPE_EXCL, SEC_SCOPE_L1, SEC_SCOPE_L2,
    SEC_SCOPE_L2_YEAR, SEC_SCOPE_MONTHMAP, SEC_SCOPE_TOPK, SIFT_L2_HAS_MONTHMAP, SIFT_L2_HAS_TOPK,
    SIFT_PAR_SHARD_L1_OFF64, SIFT_PAR_SHARD_MAGIC, SIFT_PAR_SHARD_OFF64, SIFT_SCOPE_KEY_BLOCK,
    SIFT_SCOPE_SECTIONS_CAP, SIFT_SCOPE_SPILL_BLK, SIFT_SCOPE_TOPK_CAP, SIFT_SEC_FOOTER_OFF64,
    SIFT_SEC_LZ4, SIFT_SEC_TOPK_BLOCKS, SIFT_SEC_TOPK_BLOCKS64, SIFT_SMETA_DSETS,
    SIFT_SMETA_DUAL_EXCL, SIFT_SMETA_L0_OFF64, SIFT_SMETA_L1_OFF64, SIFT_SMETA_L2_ONLY,
    SIFT_SMETA_OFF64, SIFT_SMETA_TOPK_DELTA, SIFT_SMETA_TOPK_WIDE, SIFT_SMETA_VAR_TOPK,
    SIFT_TOPK_COMPACT_GRANS, SiftEmitC, SiftEmitStreamStitchC, SiftKeyExclC, SiftKeyNodeRecC,
    SiftKeyRecC, SiftOptWritersC, SiftParShardFooterC, SiftScopeDayBlockEntryC,
    SiftScopeExclFooterC, SiftScopeExclKeyC, SiftScopeExclMonthCellC, SiftScopeL1NodeC,
    SiftScopeL2RootC, SiftScopeMetaC, SiftScopeNewestC, SiftScopePoolBudgetC, SiftScopePoolC,
    SiftScopeSecEntryC, SiftScopeSectionC, SiftScopeTopKBlock64C, SiftScopeTopKBlockC,
    SiftScopeWriteC, SiftScopeYearCellC, SiftTopKHeapC, StringInfoDataC,
    sift_f2a_allocset_exact_create, sift_f2a_bytes_read, sift_f2a_emit_stream_register_reset,
    sift_f2a_mcxt_delete, sift_f2a_mcxt_mem_allocated, sift_f2a_mcxt_switch, sift_f2a_scope_write,
    sift_f2a_scope_write_flat_fn, sift_f2a_scope_write_pad, sift_f2a_scpool_borrow_fn,
    sift_f2a_scpool_read_fn, sift_f2a_scpool_write_cb_fn, sift_f2a_spill_stream_to_write,
    sift_f2a_temp_file_limit,
};
use crate::f2a_cube_ffi::dayblock::{sift_sday_free, sift_syear_free};
use crate::f2a_cube_ffi::dayblock_emit::{
    sift_rs_f2a_emit_dayblocks_key, sift_rs_f2a_emit_excl_key, sift_rs_f2a_emit_years_key,
};
use crate::f2a_cube_ffi::emit::{
    scope_monthmap_offset, sift_emit_end_section, sift_rs_f2a_emit_begin_section,
    sift_rs_f2a_emit_l0_section, sift_rs_f2a_emit_l1_node, sift_rs_f2a_emit_l2_root,
    sift_rs_f2a_emit_tail_sections, sift_rs_f2a_scope_stream_range,
};
use crate::f2a_cube_ffi::heap::sift_rs_f2a_topk_write;
use crate::f2a_cube_ffi::opt_stream::{
    sift_opt_writers_init, sift_opt_writers_set_budget, sift_rs_f2a_opt_writers_close,
};
use crate::f2a_cube_ffi::pool::{
    sift_rs_f2a_scpool_append, sift_rs_f2a_scpool_init, sift_scpool_attach_budget,
    sift_scpool_close, sift_scpool_close_unwind,
};
use crate::f2a_cube_ffi::topk::{
    sift_hdr_rings, sift_ring_count, sift_ring_start, sift_rings_bytes,
    sift_rs_f2a_scope_topk_get_ring, sift_topk_read,
};
use crate::f2a_cube_ffi::wire::{scope_inner_lz4, si_append};
use crate::f2a_cube_ffi::{align8_u64, palloc_in, pfree, set_err};
use crate::flip5_agg_exec::sift_host_current_mcxt;

pub(crate) mod finish;
pub(crate) mod init;
pub(crate) mod topk;

pub use finish::{
    sift_emit_stream_abort, sift_emit_stream_stitch_info, sift_key_rec_free,
    sift_rs_f2a_emit_stream_finish, sift_rs_f2a_emit_stream_shard_finish,
    sift_rs_f2a_emit_stream_stitch_root,
};
pub use init::{sift_rs_f2a_emit_stream_begin, sift_rs_f2a_emit_stream_shard_begin};
pub use topk::{
    sift_rs_f2a_emit_stream_key, sift_rs_f2a_emit_stream_key_begin,
    sift_rs_f2a_emit_stream_key_finish, sift_rs_f2a_emit_stream_l1_node,
    sift_rs_f2a_emit_stream_stitch_l1_desc,
};

const SIFT_EMIT_STREAM_POOL_CAP: u64 = 2 * 1024 * 1024;
const SIFT_MEM_POOL_MAX_INLINE: u64 = ((PG_MAX_ALLOC_SIZE / 2) - 1) as u64;
use sift_abi::format::SIFT_CC_ALG_LZ4;
use sift_abi::format::SIFT_CC_ALG_ZSTD;
const SIFT_SCOPE_TOPK_LZ4_MIN_PCT: usize = 10;

#[inline]
const fn scope_ring_offset(r: &SiftScopeL2RootC) -> u64 {
    ((r.reserved0 as u64) << 32) | (r.topk_off as u64)
}

#[inline]
pub(crate) unsafe fn key_excl_free(e: *mut *mut SiftKeyExclC) {
    // SAFETY: `e` is valid.
    let p = unsafe { *e };
    if !p.is_null() {
        // SAFETY: frees all sub-tables and the `SiftKeyExclC` itself.
        unsafe {
            crate::f2a_cube_ffi::free_excl_tables(
                &mut (*p).all,
                Some(&mut (*p).years),
                &mut (*p).months,
                &mut (*p).days,
                p.cast::<c_void>(),
            );
            *e = ptr::null_mut();
        }
    }
}

/// Opaque streaming emitter state allocated in Rust and anchored to a PG `mcxt`.
#[derive(Debug)]
pub struct SiftEmitStreamState {
    mcxt: *mut HostMemCtx,
    peak_root: *mut HostMemCtx,
    peak_bytes: *mut u64,
    closed: bool,
    shard_mode: bool,
    in_key: bool,
    key_l1_first: u32,
    key_l1_count: u32,

    local_out: SiftScopeWriteC,
    out: *mut SiftScopeWriteC,
    dir: [SiftScopeSecEntryC; SIFT_SCOPE_SECTIONS_CAP],
    nsec: u32,
    l1_start: u64,
    desc_limit: u64,
    shared_room: u64,
    sharing_room: bool,
    pool_budget: *mut SiftScopePoolBudgetC,
    opt: *mut SiftOptWritersC,

    wide: bool,
    nrings: u32,
    has_time: bool,
    has_excl: bool,
    off64: bool,
    l0_off64: bool,
    l1_off64: bool,

    nkeys: u32,
    root_pool: SiftScopePoolC,
    has_root_pool: bool,
    keydir: Vec<i64>,
    l1_desc_pool: SiftScopePoolC,
    has_l1_desc_pool: bool,
    l1_hi_pool: SiftScopePoolC,
    has_l1_hi_pool: bool,
    nnodes: u32,
    topk_pool: SiftScopePoolC,
    has_topk_pool: bool,
    raw_topk: bool,
    topk_wr: SiftScopeWriteC,
    topk_blk: StringInfoDataC,
    topk_blk_keys: u32,
    topk_raw: u64,
    topk_dir: Vec<SiftScopeTopKBlock64C>,
    mm_pool: SiftScopePoolC,
    mm_wr: SiftScopeWriteC,
    has_mm_pool: bool,
    l2_pool: SiftScopePoolC,
    l2_wr: SiftScopeWriteC,
    has_l2_pool: bool,
    year_pool: SiftScopePoolC,
    year_wr: SiftScopeWriteC,
    has_year_pool: bool,
    year_desc_pool: SiftScopePoolC,
    has_year_desc_pool: bool,
    nyears: u32,
    day_pool: SiftScopePoolC,
    day_wr: SiftScopeWriteC,
    has_day_pool: bool,
    day_desc_pool: SiftScopePoolC,
    has_day_desc_pool: bool,
    ndays: u32,
    excl_pool: SiftScopePoolC,
    excl_wr: SiftScopeWriteC,
    has_excl_pool: bool,
    excl_key_pool: SiftScopePoolC,
    has_excl_key_pool: bool,
    excl_year_pool: SiftScopePoolC,
    has_excl_year_pool: bool,
    excl_month_pool: SiftScopePoolC,
    has_excl_month_pool: bool,
    excl_db_pool: SiftScopePoolC,
    has_excl_db_pool: bool,
    nexcl_keys: u32,
    nexcl_years: u32,
    nexcl_months: u32,
    nexcl_dbs: u32,

    tmp_years: *mut SiftScopeYearCellC,
    cap_tmp_years: u32,
    tmp_days: *mut SiftScopeDayBlockEntryC,
    cap_tmp_days: u32,
    tmp_ekeys: *mut SiftScopeExclKeyC,
    cap_tmp_ekeys: u32,
    tmp_eyears: *mut SiftScopeYearCellC,
    cap_tmp_eyears: u32,
    tmp_emonths: *mut SiftScopeExclMonthCellC,
    cap_tmp_emonths: u32,
    tmp_edbs: *mut SiftScopeDayBlockEntryC,
    cap_tmp_edbs: u32,
}

impl SiftEmitStreamState {
    fn all_pools_mut(&mut self) -> [(&mut SiftScopePoolC, &mut bool); 15] {
        [
            (&mut self.root_pool, &mut self.has_root_pool),
            (&mut self.l1_desc_pool, &mut self.has_l1_desc_pool),
            (&mut self.l1_hi_pool, &mut self.has_l1_hi_pool),
            (&mut self.topk_pool, &mut self.has_topk_pool),
            (&mut self.mm_pool, &mut self.has_mm_pool),
            (&mut self.l2_pool, &mut self.has_l2_pool),
            (&mut self.year_pool, &mut self.has_year_pool),
            (&mut self.year_desc_pool, &mut self.has_year_desc_pool),
            (&mut self.day_pool, &mut self.has_day_pool),
            (&mut self.day_desc_pool, &mut self.has_day_desc_pool),
            (&mut self.excl_pool, &mut self.has_excl_pool),
            (&mut self.excl_key_pool, &mut self.has_excl_key_pool),
            (&mut self.excl_year_pool, &mut self.has_excl_year_pool),
            (&mut self.excl_month_pool, &mut self.has_excl_month_pool),
            (&mut self.excl_db_pool, &mut self.has_excl_db_pool),
        ]
    }

    unsafe fn close_all_pools(&mut self, unwind: bool) {
        for (p, flag) in self.all_pools_mut() {
            if *flag {
                *flag = false;
                if unwind {
                    // SAFETY: unwind-closes pool.
                    unsafe { sift_scpool_close_unwind(p) };
                } else {
                    // SAFETY: closes pool.
                    unsafe { sift_scpool_close(p) };
                }
            }
        }
    }

    unsafe fn free_tmp_arrays(&mut self) {
        // SAFETY: frees reusable PG scratch arrays.
        unsafe {
            pfree(self.tmp_years.cast::<c_void>());
            self.tmp_years = ptr::null_mut();
            pfree(self.tmp_days.cast::<c_void>());
            self.tmp_days = ptr::null_mut();
            pfree(self.tmp_ekeys.cast::<c_void>());
            self.tmp_ekeys = ptr::null_mut();
            pfree(self.tmp_eyears.cast::<c_void>());
            self.tmp_eyears = ptr::null_mut();
            pfree(self.tmp_emonths.cast::<c_void>());
            self.tmp_emonths = ptr::null_mut();
            pfree(self.tmp_edbs.cast::<c_void>());
            self.tmp_edbs = ptr::null_mut();
        }
    }

    unsafe fn sample_peak(&self) {
        if !self.peak_bytes.is_null() && !self.peak_root.is_null() {
            // SAFETY: queries allocated bytes in `peak_root`.
            let cur = unsafe { sift_f2a_mcxt_mem_allocated(self.peak_root, true) } as u64;
            // SAFETY: updates `*self.peak_bytes`.
            unsafe {
                if cur > *self.peak_bytes {
                    *self.peak_bytes = cur;
                }
            }
        }
    }
}

fn zero_write() -> SiftScopeWriteC {
    crate::f2a_cube_ffi::empty_write()
}

unsafe fn init_pool(
    p: *mut SiftScopePoolC,
    wr: Option<&mut SiftScopeWriteC>,
    flag: &mut bool,
    mcxt: *mut HostMemCtx,
    limit: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: initializes pool in `mcxt`.
    crate::try_status!(unsafe { sift_rs_f2a_scpool_init(p, mcxt, limit, err) });
    if let Some(w) = wr {
        *w = zero_write();
        // SAFETY: returns the static `sift_scpool_write_cb` C callback pointer.
        w.append = unsafe { sift_f2a_scpool_write_cb_fn() };
        w.arg = p.cast::<c_void>();
    }
    *flag = true;
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_scpool_stream_and_close`.
///
/// # Safety
/// `out` and `p` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scpool_stream_and_close(
    out: *mut SiftScopeWriteC,
    p: *mut SiftScopePoolC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `p` is valid.
    let pr = unsafe { &mut *p };
    let st = if pr.nrefs > 0 {
        let sec = SiftScopeSectionC {
            p: ptr::null(),
            len: pr.len,
            off: 0,
            // SAFETY: returns the static `sift_scpool_read` C callback pointer.
            read: unsafe { sift_f2a_scpool_read_fn() },
            arg: p.cast::<c_void>(),
        };
        // SAFETY: streams pool with borrowed refs.
        unsafe { sift_rs_f2a_scope_stream_range(out, &sec, 0, pr.len, err) }
    } else if pr.spill.file.is_null() {
        if pr.len > 0 {
            // SAFETY: writes inline bytes directly.
            unsafe {
                sift_f2a_scope_write(
                    out.cast::<c_void>(),
                    pr.bytes.data.cast::<c_void>(),
                    pr.len,
                    err,
                )
            }
        } else {
            SiftStatus::Ok
        }
    } else {
        // SAFETY: streams compressed spill blocks via thin C helper.
        unsafe { sift_f2a_spill_stream_to_write(out, &mut pr.spill, err) }
    };
    // SAFETY: closes pool regardless of error status? Wait: on error in C it unwinds; close cleanly if Ok.
    if st.is_ok() {
        // SAFETY: closes pool.
        unsafe { sift_scpool_close(p) };
    }
    st
}

unsafe fn stream_and_close_pool(
    out: *mut SiftScopeWriteC,
    p: *mut SiftScopePoolC,
    flag: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if !*flag {
        return SiftStatus::Ok;
    }
    // SAFETY: streams and closes pool.
    let st = unsafe { sift_rs_f2a_scpool_stream_and_close(out, p, err) };
    if st.is_ok() {
        *flag = false;
    }
    st
}

/// C-ABI export for `sift_emit_stream_mem_used`.
///
/// # Safety
/// `st` must be valid.
pub unsafe extern "C" fn sift_emit_stream_mem_used(st: *const SiftEmitStreamState) -> u64 {
    // SAFETY: queries allocated bytes in `st.mcxt`.
    unsafe { sift_f2a_mcxt_mem_allocated((*st).mcxt, true) as u64 }
}

fn stream_pool_share_limit(cap: u64, avail: u64) -> u64 {
    let lim_cap = SIFT_MEM_POOL_MAX_INLINE;
    let base = cap.max(1024);
    if base > lim_cap || avail >= (lim_cap + 1) + lim_cap.div_ceil(2) - cap.min(lim_cap + 1) {
        return lim_cap;
    }
    let half_lim = (avail + cap) / 3;
    if half_lim < base {
        return base - 1;
    }
    let max_m = 2u64 << (63 - half_lim.leading_zeros());
    (max_m - 1).min(lim_cap)
}

unsafe fn stream_share_room(s: &mut SiftEmitStreamState) {
    // SAFETY: queries stream memory usage.
    let used = unsafe { sift_emit_stream_mem_used(s) };
    let avail = s.shared_room.saturating_sub(used);
    for (p, flag) in s.all_pools_mut() {
        if *flag && p.spill.file.is_null() {
            p.limit = stream_pool_share_limit(p.bytes.maxlen as u64, avail);
        }
    }
}

/// C-ABI export for `sift_emit_stream_set_budget`.
///
/// # Safety
/// `st` must be valid; `budget` may be null.
pub unsafe extern "C" fn sift_emit_stream_set_budget(
    st: *mut SiftEmitStreamState,
    budget: *mut SiftScopePoolBudgetC,
) {
    // SAFETY: `st` is valid.
    let s = unsafe { &mut *st };
    s.pool_budget = budget;
    for (p, flag) in s.all_pools_mut() {
        if *flag {
            if !budget.is_null() && p.spill.file.is_null() {
                p.spill.blk = SIFT_SCOPE_SPILL_BLK;
            }
            // SAFETY: attaches shared budget.
            unsafe { sift_scpool_attach_budget(p, budget) };
        }
    }
    if !s.opt.is_null() {
        // SAFETY: attaches shared budget to opt writers.
        unsafe { sift_opt_writers_set_budget(s.opt, budget.cast::<c_void>()) };
    }
}

/// C-ABI export for `sift_emit_stream_share_room`.
///
/// # Safety
/// `st` must be valid.
pub unsafe extern "C" fn sift_emit_stream_share_room(st: *mut SiftEmitStreamState, room: u64) {
    // SAFETY: `st` is valid.
    let s = unsafe { &mut *st };
    s.shared_room = room;
    s.sharing_room = true;
    // SAFETY: recomputes per-pool inline limits.
    unsafe { stream_share_room(s) };
}

/// C-ABI export for `sift_emit_stream_set_peak`.
///
/// # Safety
/// `st` must be valid.
pub unsafe extern "C" fn sift_emit_stream_set_peak(
    st: *mut SiftEmitStreamState,
    root_cx: *mut HostMemCtx,
    peak_bytes: *mut u64,
) {
    // SAFETY: `st` is valid.
    unsafe {
        (*st).peak_root = root_cx;
        (*st).peak_bytes = peak_bytes;
    }
}

/// C-ABI export for `sift_emit_stream_opt`.
///
/// # Safety
/// `st` may be null or valid.
pub unsafe extern "C" fn sift_emit_stream_opt(
    st: *mut SiftEmitStreamState,
) -> *mut SiftOptWritersC {
    if st.is_null() {
        ptr::null_mut()
    } else {
        // SAFETY: `st` is non-null.
        unsafe { (*st).opt }
    }
}

/// C-ABI export for `sift_emit_stream_is_shard`.
///
/// # Safety
/// `st` may be null or valid.
pub unsafe extern "C" fn sift_emit_stream_is_shard(st: *const SiftEmitStreamState) -> bool {
    // SAFETY: `st` is checked for null.
    !st.is_null() && unsafe { (*st).shard_mode }
}

/// C-ABI export for `sift_emit_stream_set_opt`.
///
/// # Safety
/// `st` may be null or valid.
pub unsafe extern "C" fn sift_emit_stream_set_opt(
    st: *mut SiftEmitStreamState,
    opt: *mut SiftOptWritersC,
) {
    if !st.is_null() {
        // SAFETY: `st` is non-null.
        unsafe { (*st).opt = opt };
    }
}

/// MemoryContext reset callback invoked by PG when `st.mcxt` resets/deletes on error.
///
/// # Safety
/// `arg` must be a live `*mut SiftEmitStreamState` registered by `emit_stream_alloc_init`.
pub unsafe extern "C" fn sift_rs_f2a_emit_stream_reset_cb(arg: *mut c_void) {
    if arg.is_null() {
        return;
    }
    // SAFETY: borrows `st` to check `closed`.
    let st = arg.cast::<SiftEmitStreamState>();
    // SAFETY: `st` is live until either `stream_close` or this callback drops it.
    let closed = unsafe { (*st).closed };
    if closed {
        return;
    }
    // SAFETY: reclaims ownership and unwind-closes all pools before PG deletes `mcxt`.
    let mut b = unsafe { Box::from_raw(st) };
    b.closed = true;
    // SAFETY: closes pools and opt writers in unwind mode.
    unsafe {
        b.close_all_pools(true);
        if !b.opt.is_null() {
            let mut eb = SiftErrBuf::zeroed();
            let _ = sift_rs_f2a_opt_writers_close(b.opt, true, &mut eb);
        }
    }
}

unsafe fn stream_close(st: *mut SiftEmitStreamState, unwind: bool) {
    if st.is_null() {
        return;
    }
    // SAFETY: `st` is non-null.
    if unsafe { (*st).closed } {
        return;
    }
    // SAFETY: marks closed BEFORE `MemoryContextDelete` so the reset callback is a no-op.
    let mut b = unsafe { Box::from_raw(st) };
    b.closed = true;
    // SAFETY: frees buffers, closes pools, deletes `b.mcxt`.
    unsafe {
        if !b.topk_blk.data.is_null() {
            pfree(b.topk_blk.data.cast::<c_void>());
            b.topk_blk = StringInfoDataC::default();
        }
        b.free_tmp_arrays();
        b.close_all_pools(unwind);
        if !b.opt.is_null() {
            let mut eb = SiftErrBuf::zeroed();
            let _ = sift_rs_f2a_opt_writers_close(b.opt, unwind, &mut eb);
        }
        sift_f2a_mcxt_delete(b.mcxt);
    }
}
