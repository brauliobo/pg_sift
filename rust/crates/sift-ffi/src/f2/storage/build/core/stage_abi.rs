//! Shared C-ABI mirrors, constants, and host-safe C hook imports for
//! `build_ffi::{stage, stage_cursor, stage_merge}`.

use core::ffi::{c_int, c_void};
use core::sync::atomic::AtomicU32;
pub use sift_abi::format::{SIFT_KEY_DESC, SIFT_KEY_NULLS_FIRST};
pub use sift_abi::pg::BLCKSZ;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2d_storage_ffi::abi::CPendDelRec;
use crate::f2d_storage_ffi::granule_abi::CStringInfoData;
use crate::r3_f2_gp_ffi::build_ffi::{CBuildRange, CStageSliceCursor};
use crate::r3_f2_gp_ffi::granule_abi::SIFT_CELL_INT;
use crate::r3_f2_gp_ffi::p1_codecs_ffi::CF2Rel;
use crate::r3_f2_gp_ffi::rowbuf_ffi::{CCell, CPartSpec, CRowBuf};
use crate::r3_f2_gp_ffi::stage_slice_ffi::{CStageChunkHdr, CStageDel, CStageDelHash};

pub use crate::f2::storage::abi::consts::SIFT_EPOCH_NONE;
pub const SIFT_STAGE_DIRECT_BUCKETS: usize = 64;
pub const SIFT_STAGE_FANIN_CAP: usize = 64;
pub const SIFT_STAGE_CURSOR_READAHEAD: usize = 262_144;
pub const SIFT_STAGE_CHUNK_ROWS: u32 = 8192;
pub const SIFT_STAGE_CHUNK_TARGET_RAW: u32 = 262_144;
pub const STAGE_EPOCH_FANIN: c_int = 8;
pub use crate::f2::storage::abi::consts::INDEX_MAX_KEYS;

/* Stat field IDs for `sift_r3_st_stats_add` (SIFT_TESTING) */
pub const STAT_BUF_FILE_SEEKS: c_int = 1;
pub const STAT_CHUNKS_DECODED: c_int = 2;
pub const STAT_EVICTIONS: c_int = 3;
pub const STAT_REDUCE_PASSES: c_int = 4;
pub const STAT_VAL_PAYLOAD_DECODED: c_int = 5;
pub const STAT_VAL_TEMP_BYTES: c_int = 6;
pub const STAT_WRITE_PAYLOAD_ROWS: c_int = 7;

/// C-ABI mirror of `StagePosition` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CStagePosition {
    pub offset: i64,
    pub fileno: c_int,
    pub _pad: u32,
}

/// C-ABI mirror of `StageHead` (48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CStageHead {
    pub ram: u64,
    pub disk: CStagePosition,
    pub weight: u64,
    pub resident: usize,
    pub spilled: u32,
    pub _pad: u32,
}

/// C-ABI mirror of `StageReduce` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CStageReduce {
    pub files: [*mut c_void; 2],
    pub end_fileno: [c_int; 2],
    pub end_offset: [i64; 2],
}

impl Default for CStageReduce {
    fn default() -> Self {
        Self {
            files: [core::ptr::null_mut(); 2],
            end_fileno: [0; 2],
            end_offset: [0; 2],
        }
    }
}

/// C-ABI mirror of `SiftF2StageSlice` (72 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CStageSlice {
    pub part_idx: u32,
    pub worker_id: u32,
    pub bucket_id: u16,
    pub _pad0: u16,
    pub nrows: u32,
    pub ndels: u32,
    pub raw_len: u32,
    pub comp_len: u32,
    pub key_raw_len: u32,
    pub key_comp_len: u32,
    pub keys_only: bool,
    pub in_spill: bool,
    pub _pad1: u16,
    pub fileno: c_int,
    pub _pad2: u32,
    pub offset: i64,
    pub dp: u64,
    pub local_ptr: *mut c_void,
}

impl Default for CStageSlice {
    fn default() -> Self {
        Self {
            part_idx: 0,
            worker_id: 0,
            bucket_id: 0,
            _pad0: 0,
            nrows: 0,
            ndels: 0,
            raw_len: 0,
            comp_len: 0,
            key_raw_len: 0,
            key_comp_len: 0,
            keys_only: false,
            in_spill: false,
            _pad1: 0,
            fileno: 0,
            _pad2: 0,
            offset: 0,
            dp: 0,
            local_ptr: core::ptr::null_mut(),
        }
    }
}

/// C-ABI mirror of `StageNode` header (80 bytes before flexible `data[]`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CStageNode {
    pub slice: CStageSlice,
    pub next: u64,
}

/// C-ABI mirror of `SiftF2StageWorkerSlot` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CStageWorkerSlot {
    pub heads_dp: u64,
    pub spilled: bool,
    pub _pad0: [u8; 7],
    pub p1_dp: u64,
    pub p1_len: usize,
}

/// C-ABI mirror of `SiftF2StageClaims` (272 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct CStageClaims {
    pub next: AtomicU32,
    pub bucket_rem: [AtomicU32; SIFT_STAGE_DIRECT_BUCKETS],
    pub _pad: u32,
    pub order: u64,
}

/// C-ABI mirror of `StageSliceIter` (136 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CStageSliceIter {
    pub part: c_int,
    pub worker: c_int,
    pub head: CStageHead,
    pub file: *mut c_void,
    pub slice: CStageSlice,
}

impl Default for CStageSliceIter {
    fn default() -> Self {
        Self {
            part: 0,
            worker: 0,
            head: CStageHead::default(),
            file: core::ptr::null_mut(),
            slice: CStageSlice::default(),
        }
    }
}

/// C-ABI mirror of `SiftLoserNode` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CLoserNode {
    pub cursor_idx: i32,
    pub _pad: u32,
    pub epoch: i64,
    pub key_hi: u64,
    pub key_lo: u64,
}

/// C-ABI mirror of `SiftLoserTree` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CLoserTree {
    pub k: c_int,
    pub k_pow2: c_int,
    pub tree: *mut CLoserNode,
    pub cursors: *mut *mut CStageSliceCursor,
    pub cut: *const c_void,
    pub keys_cover_order: bool,
    pub _pad: [u8; 7],
}

/// C-ABI mirror of `StageScratchSlab` (24 bytes before flexible `data[]`).
#[repr(C)]
#[derive(Debug)]
pub struct CStageScratchSlab {
    pub next: *mut CStageScratchSlab,
    pub cap: usize,
    pub used: usize,
}

/// C-ABI mirror of `StageSliceCursorExt` (320 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct CStageSliceCursorExt {
    pub pub_: CStageSliceCursor,
    pub emit_cells: *mut CCell,
    pub emit_elem: *mut *mut CCell,
    pub emit_elem_buf: *mut *mut CCell,
    pub emit_elem_cap: *mut u32,
    pub emit_ncols: c_int,
    pub _pad: u32,
}

/// C-ABI mirror of `SiftF2Stage` (680 bytes, or 688 bytes with `SIFT_TESTING`).
#[repr(C)]
#[derive(Debug)]
pub struct CF2Stage {
    pub f: *const CF2Rel,
    pub cut: [u8; 40],
    pub epoch_rows: c_int,
    pub _pad0: u32,
    pub splits: *const CBuildRange,
    pub nparts: c_int,
    pub _pad1: u32,
    pub budget: usize,
    pub work_cap: usize,
    pub pool_cap: usize,
    pub pool_used: usize,
    pub spilled_slices: u64,
    pub shared_pool_used: *mut u64,
    pub parallel: bool,
    pub direct_spill: bool,
    pub keys_cover_order: bool,
    pub _pad2: [u8; 5],
    pub key_spec: CPartSpec,
    pub key_kinds: [c_int; INDEX_MAX_KEYS],
    pub key_order: [u16; INDEX_MAX_KEYS],
    pub worker_id: c_int,
    pub nparticipants: c_int,
    pub dsa: *mut c_void,
    pub fileset: *mut c_void,
    pub slots: *mut CStageWorkerSlot,
    pub cx: *mut c_void,
    pub pool_cx: *mut c_void,
    pub nbuckets: c_int,
    pub _pad3: u32,
    pub spill_buckets: *mut *mut c_void,
    pub perm: *mut c_int,
    pub perm_cap: c_int,
    pub _pad4: u32,
    pub slice_buf: CStringInfoData,
    pub dels_tmp: *mut CStageDel,
    pub dels_cap: c_int,
    pub _pad5: u32,
    pub heads: *mut CStageHead,
    pub reduce: CStageReduce,
    pub p1: *mut c_void,
    pub shared_codecs: *mut c_void,
    #[cfg(feature = "testing")]
    pub stats: *mut c_void,
}

const _: () = assert!(core::mem::size_of::<CStagePosition>() == 16);
const _: () = assert!(core::mem::size_of::<CStageHead>() == 48);
const _: () = assert!(core::mem::size_of::<CStageReduce>() == 40);
const _: () = assert!(core::mem::size_of::<CStageSlice>() == 72);
const _: () = assert!(core::mem::size_of::<CStageNode>() == 80);
const _: () = assert!(core::mem::size_of::<CStageWorkerSlot>() == 32);
const _: () = assert!(core::mem::size_of::<CStageClaims>() == 272);
const _: () = assert!(core::mem::size_of::<CStageSliceIter>() == 136);
const _: () = assert!(core::mem::size_of::<CLoserNode>() == 32);
const _: () = assert!(core::mem::size_of::<CLoserTree>() == 40);
const _: () = assert!(core::mem::size_of::<CStageScratchSlab>() == 24);
#[cfg(not(feature = "testing"))]
const _: () = assert!(core::mem::size_of::<CF2Stage>() == 680);
#[cfg(feature = "testing")]
const _: () = assert!(core::mem::size_of::<CF2Stage>() == 688);

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[inline]
pub unsafe fn stage_cut_epoch_kind(st: &CF2Stage) -> c_int {
    // SAFETY: `epoch_kind` is at offset 20 in `SiftCompactCut` (40 bytes).
    unsafe { *st.cut.as_ptr().add(20).cast::<c_int>() }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[inline]
pub unsafe fn stage_set_cut_epoch_kind(st: &mut CF2Stage, kind: c_int) {
    // SAFETY: `epoch_kind` is at offset 20 in `SiftCompactCut`.
    unsafe { *st.cut.as_mut_ptr().add(20).cast::<c_int>() = kind };
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[inline]
pub unsafe fn spec_int_keys(spec: &CPartSpec) -> c_int {
    let mut n = 0;
    // SAFETY: `sort_cols` and `kinds` are valid for `nsort` entries.
    unsafe {
        while n < spec.nsort
            && *spec.kinds.add(*spec.sort_cols.add(n as usize) as usize) == SIFT_CELL_INT as c_int
        {
            n += 1;
        }
    }
    n
}

#[inline]
pub fn stage_rowbuf_used(rb: &CRowBuf) -> u64 {
    let slot_alloc = (rb.max as u64) * (rb.row_slot_bytes as u64);
    let var_bytes = rb.mem_bytes.saturating_sub(slot_alloc);
    (rb.n as u64) * (rb.row_slot_bytes as u64) + var_bytes
}

#[inline]
pub unsafe fn sift_r3_st_temp_file_limit() -> c_int {
    unsafe { crate::r3_f2_gp_ffi::f2_part_ffi::format_abi::sift_r3_pf_temp_file_limit() }
}
#[inline]
pub unsafe fn sift_r3_st_mem_maint_kb() -> usize {
    crate::r3_core_ffi::memtrack::sift_mem_maint_kb() as usize
}
#[inline]
pub unsafe fn sift_r3_st_chunk_cx(ptr: *const c_void) -> *mut c_void {
    unsafe { sift_r3_host_mcxt_chunk_ctx(ptr.cast_mut()) }
}
#[inline]
pub unsafe fn sift_r3_st_index_nkeys(index: *mut c_void) -> c_int {
    unsafe { crate::r3_f2_gp_ffi::uniq_ffi::sift_r3_uniq_index_nkeyatts(index) }
}
#[inline]
pub unsafe fn sift_r3_st_unique_order_matches_try(
    index: *mut c_void,
    f: *const CF2Rel,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_f2_gp_ffi::uniq_ffi::unique::sift_r3_f2_unique_order_matches(
            index,
            f.cast(),
            out,
            err,
        )
    }
}
#[inline]
pub unsafe fn sift_r3_st_rel_cut(f: *const CF2Rel, cut_out: *mut u8) {
    let c = unsafe { crate::f2d_storage_ffi::prune_ffi::sift_f2_rel_cut(f.cast()) };
    unsafe {
        core::ptr::copy_nonoverlapping(
            (&raw const c).cast::<u8>(),
            cut_out,
            core::mem::size_of_val(&c),
        );
    }
}
#[inline]
pub unsafe fn sift_r3_st_epoch_cut_splits(cut: *const u8, spec: *const CPartSpec) -> bool {
    unsafe {
        crate::f2_derived_compact_ffi::compact_epoch::sift_epoch_cut_splits(cut.cast(), spec.cast())
    }
}
#[inline]
pub unsafe fn sift_r3_st_epoch_of_row(
    cut: *const u8,
    spec: *const CPartSpec,
    rb: *const CRowBuf,
    row: c_int,
) -> i64 {
    unsafe {
        crate::f2_derived_compact_ffi::compact_epoch::sift_epoch_of_row(
            cut.cast(),
            spec.cast(),
            rb.cast(),
            row,
        )
    }
}
#[inline]
pub unsafe fn sift_r3_st_epoch_part_flag(cut: *const u8, epoch: i64) -> u32 {
    unsafe { crate::f2_derived_compact_ffi::compact_epoch::sift_epoch_part_flag(cut.cast(), epoch) }
}
#[inline]
pub unsafe fn sift_r3_st_rowbuf_at_cap(rb: *const CRowBuf, extra: c_int) -> bool {
    let max_rows = unsafe { crate::r3_f2_gp_ffi::rowbuf_ffi::sift_r3_rb_row_cap() };
    let max_elems = unsafe { crate::r3_f2_gp_ffi::rowbuf_ffi::sift_r3_rb_elem_cap() } as u32;
    let headroom = (max_elems / 16).min(1u32 << 20);
    let r = unsafe { &*rb };
    if i64::from(r.n) + i64::from(extra) >= max_rows {
        return true;
    }
    for gi in 0..r.ngroups.max(0) as usize {
        let g = unsafe { *r.groups.add(gi) } as usize;
        if unsafe { *r.nelem.add(g) } >= max_elems.saturating_sub(headroom) {
            return true;
        }
    }
    false
}
#[inline]
pub unsafe fn sift_r3_st_rowbuf_sort_perm_try(
    rb: *const CRowBuf,
    spec: *const CPartSpec,
    perm: *mut c_int,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2_part_l0_ffi::rowbuf_sort::sift_rowbuf_sort_perm(rb.cast(), spec.cast(), perm);
    }
    SiftStatus::Ok
}
#[allow(clippy::too_many_arguments)]
#[inline]
pub unsafe fn sift_r3_st_rowbuf_add_try(
    rb: *mut CRowBuf,
    tid: u64,
    xmin: u32,
    cmin: u32,
    subxid: u32,
    key: *const u8,
    cells: *const CCell,
    elem: *const *const CCell,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_f2_gp_ffi::rowbuf_ffi::sift_r3_rowbuf_add(
            rb, tid, xmin, cmin, subxid, key, cells, elem, err,
        )
    }
}
#[inline]
pub unsafe fn sift_r3_st_p1_free(p1: *mut c_void) {
    unsafe { crate::r3_f2_gp_ffi::p1_codecs_ffi::sift_p1_summary_free(p1.cast()) };
}
#[inline]
pub unsafe fn sift_r3_st_shared_codecs_free(sc: *mut c_void) {
    unsafe { crate::r3_f2_gp_ffi::p1_codecs_ffi::sift_shared_codecs_free(sc.cast()) };
}
#[inline]
pub unsafe fn sift_r3_st_progress_build_mem(used: usize, budget: usize, spilled: u64) {
    crate::r3_core_ffi::progress_ops::sift_progress_build_mem(used as u64, budget as u64, spilled);
}
#[inline]
pub unsafe fn sift_r3_st_progress_build_unit() {
    crate::r3_core_ffi::progress_ops::sift_progress_build_unit();
}
#[inline]
pub unsafe fn sift_r3_st_loser_create_try(
    cx: *mut c_void,
    cursors: *mut *mut CStageSliceCursor,
    k: c_int,
    keys_cover_order: bool,
    cut: *const u8,
    out: *mut *mut CLoserTree,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = crate::f2d_storage_ffi::build_tier_anchor_ffi::sift_loser_tree_create(
            cx.cast(),
            cursors.cast(),
            k,
            keys_cover_order,
            cut.cast(),
        )
        .cast();
    }
    SiftStatus::Ok
}
#[inline]
pub unsafe fn sift_r3_st_loser_winner(lt: *const CLoserTree) -> *mut CStageSliceCursor {
    unsafe {
        crate::f2d_storage_ffi::build_tier_anchor_ffi::sift_loser_tree_winner(lt.cast()).cast()
    }
}
#[inline]
pub unsafe fn sift_r3_st_loser_advance_try(
    lt: *mut CLoserTree,
    exhausted: *mut c_int,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2d_storage_ffi::build_tier_anchor_ffi::sift_loser_tree_advance(
            lt.cast(),
            exhausted,
        );
    }
    SiftStatus::Ok
}
#[inline]
pub unsafe fn sift_r3_st_unique_order_visit_try(
    unique: *mut c_void,
    top: *const CStageSliceCursor,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_f2_gp_ffi::uniq_ffi::unique::sift_r3_f2_unique_order_visit(
            unique.cast(),
            top.cast_mut().cast(),
            err,
        )
    }
}

pub use crate::r3_f2_gp_ffi::build_ffi::pg_par_val::{
    sift_r3_st_buffile_close_slot, sift_r3_st_buffile_close_try,
    sift_r3_st_buffile_create_fileset_try, sift_r3_st_buffile_delete_fileset_try,
    sift_r3_st_buffile_export_close_try, sift_r3_st_buffile_open_fileset_try,
    sift_r3_st_buffile_read_try, sift_r3_st_dsa_alloc_no_oom_try, sift_r3_st_dsa_alloc0_try,
    sift_r3_st_gate_build_write_try, sift_r3_st_in_validation, sift_r3_st_max_safe_fds,
    sift_r3_st_phase_visit, sift_r3_st_sb_enlarge_try, sift_r3_st_stats_add,
    sift_r3_st_stats_add_pool, sift_r3_st_stats_add_spill, sift_r3_st_stats_first_claim,
    sift_r3_st_stats_set_cur,
};

#[inline]
unsafe fn sift_r3_host_mcxt_chunk_ctx(ptr: *mut c_void) -> *mut c_void {
    unsafe { crate::pg::externs::sift_r3_host_mcxt_chunk_ctx(ptr) }
}

/* Re-exports of existing Rust C-ABI stage_slice functions we can call directly */
pub use crate::r3_f2_gp_ffi::stage_slice_ffi::exports::{
    sift_r3_stage_append_slice_perm, sift_r3_stage_del_hash_build, sift_r3_stage_stream_begin,
    sift_r3_stage_stream_chunk, sift_r3_stage_stream_end, sift_stage_del_hash_find,
    sift_stage_find_split_perm,
};
pub use crate::r3_f2_gp_ffi::stage_slice_ffi::{
    CStageSliceHdr, STAGE_CHUNK_ALL_FROZEN, STAGE_COL_ALL_NULL, STAGE_COL_ALL_VALID,
    STAGE_COL_EMPTY, STAGE_COL_EMPTY_GROUP, STAGE_COL_HAS_TAG, STAGE_COL_HAS_XPAY, STAGE_ENC_CONST,
    STAGE_ENC_U8, STAGE_ENC_U16, STAGE_ENC_U32, STAGE_SLICE_MAGIC, sift_r3_stage_buffile_tell,
    sift_r3_stage_progress_spill,
};

/* Quiet helper for StageChunkHdr size check */
const _: () = assert!(core::mem::size_of::<CStageChunkHdr>() == 20);
const _: () = assert!(core::mem::size_of::<CStageDelHash>() == 24);
const _: () = assert!(core::mem::size_of::<CPendDelRec>() == 16);
