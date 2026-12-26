//! Live C-ABI cutover for `src/col/f2/build/*`.
//!
//! Replaces `commit.c`, `stream_write.c`, and `stream_finish.c`.

pub use sift_abi::format::{SIFT_F2_FMT_2_4, SIFT_PAGE_PAYLOAD};
pub use sift_abi::pg::INVALID_BLOCK_NUMBER;
mod externs;
mod externs_rust;
pub mod pg_build;
pub mod pg_par;
pub mod pg_par_val;
pub mod pg_stream;
pub mod pg_val;
pub(crate) use self::externs::{
    sift_r3_bs_abort_release_quiet, sift_r3_bs_agg_totals_begin_try,
    sift_r3_bs_agg_totals_finish_try, sift_r3_bs_alloc_grow_try, sift_r3_bs_allocset_create_try,
    sift_r3_bs_aux_begin, sift_r3_bs_aux_charge, sift_r3_bs_aux_col_stats, sift_r3_bs_aux_kll_k,
    sift_r3_bs_aux_marks, sift_r3_bs_build_budget, sift_r3_bs_build_note_tiny,
    sift_r3_bs_build_part_gen_try, sift_r3_bs_bulk_abort, sift_r3_bs_bulk_begin_try,
    sift_r3_bs_bulk_end_try, sift_r3_bs_bulk_extend_try, sift_r3_bs_bulk_run_abort,
    sift_r3_bs_bulk_run_end_try, sift_r3_bs_col_stats_begin_try, sift_r3_bs_col_stats_codes_try,
    sift_r3_bs_col_stats_finish_try, sift_r3_bs_count_stream_part, sift_r3_bs_cursor_emit_try,
    sift_r3_bs_daymask_add_section_try, sift_r3_bs_daymask_add_try, sift_r3_bs_daymask_begin_try,
    sift_r3_bs_del_route_try, sift_r3_bs_derived_abort, sift_r3_bs_derived_add_try,
    sift_r3_bs_derived_begin_try, sift_r3_bs_derived_finish_try, sift_r3_bs_dsa_alloc_try,
    sift_r3_bs_dsa_free_try, sift_r3_bs_dsa_get_address, sift_r3_bs_emit_page_io_try,
    sift_r3_bs_extlist_write_try, sift_r3_bs_format_version, sift_r3_bs_fsm_alloc_bulk_extent_try,
    sift_r3_bs_fsm_alloc_meta_page_try, sift_r3_bs_fsm_release_try, sift_r3_bs_fuse_attach_try,
    sift_r3_bs_fuse_begin_try, sift_r3_bs_fuse_can_begin_try, sift_r3_bs_fuse_decide_try,
    sift_r3_bs_fuse_end_try, sift_r3_bs_fuse_finish_try, sift_r3_bs_fuse_flush_try,
    sift_r3_bs_fuse_part_try, sift_r3_bs_granule_assemble_buf_try,
    sift_r3_bs_granule_chunk_put_buf_try, sift_r3_bs_granule_rows,
    sift_r3_bs_granule_summarize_try, sift_r3_bs_granule_xid_bounds,
    sift_r3_bs_key_marks_aux_bytes, sift_r3_bs_key_marks_begin_try,
    sift_r3_bs_key_marks_cap_subgran, sift_r3_bs_key_marks_enable_subgran_try,
    sift_r3_bs_key_marks_finish_try, sift_r3_bs_key_marks_sound_try, sift_r3_bs_kll_add_col_try,
    sift_r3_bs_kll_add_section_try, sift_r3_bs_kll_begin_try, sift_r3_bs_manifest_commit_many_try,
    sift_r3_bs_mstats_begin_try, sift_r3_bs_mstats_finish_try, sift_r3_bs_mstats_free,
    sift_r3_bs_needs_unique_sort_try, sift_r3_bs_part_add_section_try,
    sift_r3_bs_part_add_tstride_try, sift_r3_bs_part_build_desc, sift_r3_bs_part_encode_schema_try,
    sift_r3_bs_part_inline_sec_bytes, sift_r3_bs_part_inline_sections,
    sift_r3_bs_part_prepare_sections_try, sift_r3_bs_part_publish_caps_try,
    sift_r3_bs_part_secdir_init, sift_r3_bs_part_write_header_try, sift_r3_bs_part_write_try,
    sift_r3_bs_part_write_version_try, sift_r3_bs_part_zones_time_bounds,
    sift_r3_bs_preagg_add_granule_try, sift_r3_bs_preagg_basic_plan, sift_r3_bs_preagg_begin_try,
    sift_r3_bs_preagg_cell_counts_try, sift_r3_bs_preagg_finish_ng_try, sift_r3_bs_preagg_grow_try,
    sift_r3_bs_range_zone_types_try, sift_r3_bs_rel_key_spec, sift_r3_bs_release_one_part_quiet,
    sift_r3_bs_row_elems_fit_try, sift_r3_bs_rowbuf_cluster_gated_try, sift_r3_bs_rowbuf_free,
    sift_r3_bs_rowbuf_new_try, sift_r3_bs_rowbuf_reserve_child_try, sift_r3_bs_rowbuf_rows_try,
    sift_r3_bs_shred_reset_keys_try, sift_r3_bs_stage_begin_try, sift_r3_bs_stage_dsa,
    sift_r3_bs_stage_end_try, sift_r3_bs_stage_merge_try, sift_r3_bs_stage_p1_summary,
    sift_r3_bs_stage_plan_claims_try, sift_r3_bs_stage_set_shared_codecs,
    sift_r3_bs_str_arena_copy_try, sift_r3_bs_str_arena_free, sift_r3_bs_stream_point_free,
    sift_r3_bs_uniq_filter_add_try, sift_r3_bs_uniq_filter_begin_try,
    sift_r3_bs_uniq_filter_finish_try, sift_r3_bs_vers_maybe_compact_try,
};

pub mod build;
pub mod commit;
pub mod par;
pub mod stage;
pub mod stage_abi;
pub mod stage_cursor;
pub mod stage_merge;
pub mod stream_api;
pub mod stream_finish;
pub mod stream_write;
pub mod validate;

use core::ffi::{c_char, c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2d_storage_ffi::abi::{
    CColIn, CExtent, CGranuleDesc, CPartBuf, CPartDesc, CPendDelRec,
};
use crate::f2d_storage_ffi::granule_abi::{CChunkRef, CGranuleIn, CStringInfoData};
use crate::r3_f2_gp_ffi::f2_part_ffi::CSecDirEntry;
use crate::r3_f2_gp_ffi::granule_part_ffi::write_abi::{
    CColPromo, CGranuleSummaryState, CPartIn, CSecInput, CTidIndexEntry, CZone,
};
use crate::r3_f2_gp_ffi::p1_codecs_ffi::{CBuildSharedCodecs, CF2Rel};
use crate::r3_f2_gp_ffi::rowbuf_ffi::{CClusterGate, CPartSpec, CRowBuf, SIFT_BOUND_BYTES};
use crate::r3_f2_gp_ffi::stage_slice_ffi::CStageDel;

pub const INVALID_DSA_POINTER: u64 = 0;
pub const SIFT_MAX_PART_LEVEL: u16 = 2;
pub use crate::f2::storage::abi::consts::SIFT_TIER_COLD_L2;
pub const SIFT_STREAM_EXTENT_BLKS: u32 = 1024;
pub const SIFT_STREAM_STAGE_BYTES: usize = 512 * 1024;
pub const STREAM_KEEP_BUF_BYTES: u64 = 8 << 20;
pub use crate::f2::storage::abi::consts::SIFT_FRAME_ROWS;
pub use crate::f2::storage::abi::consts::SIFT_PARTHDR_VERSION_2_3;
pub const SIFT_AUX_SKIP_MIN_ROWS: u64 = 16384;
pub use crate::f2::storage::abi::consts::SIFT_POINT_MIN_ROWS;
pub const SIFT_AUX_KLL_MIN_ROWS: u64 = 32768;
pub const SIFT_AUX_KLL_FULL_ROWS: u64 = 131072;
pub const SIFT_AUX_KLL_SMALL_K: u16 = 100;
pub use crate::f2::storage::abi::consts::SIFT_PACKED_SLOT_MAX_BYTES;
pub use crate::f2::storage::abi::consts::SIFT_SKIP_DECL_TRIGRAM;
pub use crate::f2::storage::abi::consts::SIFT_SKIP_NKINDS;
pub use crate::f2::storage::abi::consts::SIFT_TRIGRAM_SATURATE;
pub use crate::f2::storage::abi::consts::SKIP_TAB_N;
pub const SIFT_INLINE_EXTENT_RESERVE: u32 = 256;
pub const SIFT_PART_HDR_SIZE: u32 = 104;
pub const SIFT_SCOPEREF_ACTIVE: c_int = 1;
pub const SIFT_SCOPEREF_PREBUILT: c_int = 2;
pub use crate::f2::storage::abi::consts::SIFT_PT_DATA;
pub const SIFT_AUX_BUDGET_SIZE: usize = 48;
pub use crate::f2::storage::abi::consts::SIFT_PREAGG_PLAN_SIZE;
pub const SIFT_KLL_COLS_SIZE: usize = 2052;
pub use crate::f2::storage::abi::consts::SIFT_MANIFEST_TIME_COLS;
pub const SIFT_GRANULE_BYTES_MAX_DEF: u64 = 128 << 20;

/// C-ABI mirror of `SiftF2BuildRange` (48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CBuildRange {
    pub lo: [u8; SIFT_BOUND_BYTES],
    pub id: u64,
}

/// C-ABI mirror of `SiftF2BuildRangeOut` (360 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CBuildRangeOut {
    pub has_part: bool,
    pub _pad0: [u8; 3],
    pub nparts: c_int,
    pub desc: CPartDesc,
    pub parts_ref: u64,
    pub dels_ref: u64,
    pub parts_cap: usize,
    pub dels_cap: usize,
    pub ndels: c_int,
    pub _pad1: u32,
}

/// C-ABI mirror of `SiftManifestEdit` (384 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CManifestEdit {
    pub part_id: u64,
    pub key_lo: *const u8,
    pub _pad_mid: [u8; 16],
    pub add_parts: *const CPartDesc,
    pub nadd: c_int,
    pub _rest: [u8; 340],
}

/// C-ABI mirror of `StageColView` (80 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CStageColView {
    pub all_null: bool,
    pub _pad0: [u8; 7],
    pub isnull: *const bool,
    pub tag: *const u8,
    pub i: *const i64,
    pub f: *const f64,
    pub s: *const *const c_char,
    pub slen: *const u32,
    pub xpay: *const *const c_char,
    pub xplen: *const u32,
    pub estart: *mut u32,
}

/// C-ABI mirror of `StageSliceCursor` (280 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CStageSliceCursor {
    pub slice: *const c_void,
    pub spec: *const CPartSpec,
    pub is_group_parent: *const bool,
    pub mem_base: *const c_char,
    pub spill_file: *mut c_void,
    pub owns_file: bool,
    pub _pad0: [u8; 3],
    pub next_fileno: c_int,
    pub next_offset: i64,
    pub mem_off: usize,
    pub nchunks: u32,
    pub chunk_idx: u32,
    pub chunk_hdrs: *mut c_void,
    pub streaming: bool,
    pub _pad1: [u8; 7],
    pub io_buf: *mut c_char,
    pub io_pos: u32,
    pub io_len: u32,
    pub io_cap: u32,
    pub _pad2: u32,
    pub comp_buf: *mut c_char,
    pub comp_cap: u32,
    pub _pad3: u32,
    pub comp_scratch: *mut CStringInfoData,
    pub raw_buf: *mut c_char,
    pub raw_cap: u32,
    pub _pad4: u32,
    pub scratch_buf: *mut c_char,
    pub scratch_used: usize,
    pub scratch_cap: usize,
    pub scratch_ovf: *mut c_void,
    pub scratch_ovf_bytes: usize,
    pub chunk_nrows: u32,
    pub row: u32,
    pub keys: *const [u8; SIFT_BOUND_BYTES],
    pub tid: *const u64,
    pub xmin: *const u32,
    pub cmin: *const u32,
    pub cols: *mut CStageColView,
    pub ndels: u32,
    pub del_at: u32,
    pub dels: *const CStageDel,
    pub all_frozen: bool,
    pub done: bool,
    pub _pad5: [u8; 6],
    pub key_hi: u64,
    pub key_lo: u64,
}

const _: () = assert!(core::mem::size_of::<CBuildRange>() == 48);
const _: () = assert!(core::mem::size_of::<CBuildRangeOut>() == 360);
const _: () = assert!(core::mem::size_of::<CManifestEdit>() == 384);
const _: () = assert!(core::mem::size_of::<CStageColView>() == 80);
const _: () = assert!(core::mem::size_of::<CStageSliceCursor>() == 280);

/// Byte-offset wrapper over `SiftF2Build` (8432 bytes).
#[repr(transparent)]
#[derive(Copy, Clone, Debug)]
pub struct CBuildPtr(pub *mut u8);

impl CBuildPtr {
    /// # Safety
    /// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
    #[inline]
    pub unsafe fn field<T>(self, off: usize) -> *mut T {
        // SAFETY: caller ensures `self.0` points to a valid `SiftF2Build` and `off` is valid.
        unsafe { self.0.add(off).cast::<T>() }
    }
    /// # Safety
    /// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
    #[inline]
    pub unsafe fn heap(self) -> *mut c_void {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.field(0) }
    }
    /// # Safety
    /// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
    #[inline]
    pub unsafe fn index(self) -> *mut c_void {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.field(8) }
    }
    /// # Safety
    /// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
    #[inline]
    pub unsafe fn f(self) -> *const CF2Rel {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.field(16) }
    }
    /// # Safety
    /// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
    #[inline]
    pub unsafe fn derived_ptr(self) -> *const c_void {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { self.field::<c_void>(24) }
    }
    /// # Safety
    /// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
    #[inline]
    pub unsafe fn cx(self) -> *mut c_void {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.field(328) }
    }
    /// # Safety
    /// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
    #[inline]
    pub unsafe fn budget(self) -> *mut u64 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { self.field(8176) }
    }
    /// # Safety
    /// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
    #[inline]
    pub unsafe fn nparticipants(self) -> *mut c_int {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { self.field(8196) }
    }
    /// # Safety
    /// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
    #[inline]
    pub unsafe fn ranges(self) -> *mut c_int {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { self.field(8240) }
    }
    /// # Safety
    /// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
    #[inline]
    pub unsafe fn splits(self) -> *mut *const CBuildRange {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { self.field(8248) }
    }
    /// # Safety
    /// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
    #[inline]
    pub unsafe fn range_out(self) -> *mut *mut CBuildRangeOut {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { self.field(8264) }
    }
    /// # Safety
    /// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
    #[inline]
    pub unsafe fn ranged_committed(self) -> *mut bool {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { self.field(8272) }
    }
    /// # Safety
    /// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
    #[inline]
    pub unsafe fn stage(self) -> *mut *mut c_void {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { self.field(8280) }
    }
    /// # Safety
    /// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
    #[inline]
    pub unsafe fn fuse(self) -> *mut *mut c_void {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { self.field(8296) }
    }
    /// # Safety
    /// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
    #[inline]
    pub unsafe fn scopes_fused(self) -> *mut u32 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { self.field(8304) }
    }
    /// # Safety
    /// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
    #[inline]
    pub unsafe fn parts_written(self) -> *mut c_int {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { self.field(8308) }
    }
}

/// Byte-offset wrapper over `SiftPartStreamWriter` (3712 bytes).
#[repr(transparent)]
#[derive(Copy, Clone, Debug)]
pub struct CStreamPtr(pub *mut u8);

macro_rules! cstream_fields {
    ($( $name:ident : $ty:ty => $off:expr ),* $(,)?) => {
        $(
            #[inline]
            pub(crate) unsafe fn $name(self) -> $ty {
                // SAFETY: caller ensures `self.0` points to a valid `SiftPartStreamWriter` at `$off`.
                unsafe { self.f($off) }
            }
        )*
    };
}

impl CStreamPtr {
    /// # Safety
    /// Caller ensures `self.0` points to a valid `SiftPartStreamWriter` and `off` is in-bounds.
    #[inline]
    pub unsafe fn f<T>(self, off: usize) -> *mut T {
        // SAFETY: caller ensures `self.0` points to a valid `SiftPartStreamWriter` and `off` is valid.
        unsafe { self.0.add(off).cast::<T>() }
    }
    cstream_fields!(
        bs: *mut *mut u8 => 0,
        rel: *mut *mut c_void => 8,
        rel_info: *mut *const CF2Rel => 16,
        part_id: *mut u32 => 24,
        part_gen: *mut u64 => 32,
        level: *mut u16 => 40,
        tier: *mut c_int => 44,
        budget: *mut usize => 48,
        shared: *mut *const CBuildSharedCodecs => 56,
        cx: *mut *mut c_void => 64,
        granule_cx: *mut *mut c_void => 72,
        gbuf: *mut *mut CRowBuf => 80,
        gbuf_str_bytes: *mut u64 => 88,
        granule_enc: *mut CPartBuf => 96,
        chunk_bodies: *mut *mut CPartBuf => 120,
        chunk_refs: *mut *mut CChunkRef => 128,
        gcols: *mut *mut CColIn => 136,
        dcodes: *mut *mut CPartBuf => 144,
        dict_seen: *mut *mut *mut u64 => 152,
        cluster_gate: *mut CClusterGate => 160,
        stream_buf: *mut CPartBuf => 176,
        streaming_started: *mut bool => 200,
        split_epochs: *mut bool => 201,
        extents: *mut *mut CExtent => 208,
        nextents: *mut c_int => 216,
        ext_cap: *mut c_int => 220,
        cur_ext: *mut CExtent => 224,
        cur_ext_blk: *mut u32 => 232,
        bulk_run: *mut *mut c_void => 240,
        fallback_w: *mut c_void => 248,
        fallback_open: *mut bool => 400,
        stream_off: *mut u64 => 408,
        gdata_bytes: *mut u64 => 416,
        gdata_comp_bytes: *mut u64 => 424,
        pages_written: *mut u64 => 432,
        est_rows: *mut u64 => 440,
        est_pages: *mut u64 => 448,
        extra_part_flags: *mut u32 => 456,
        extlist_blk: *mut u32 => 460,
        extlist_n: *mut c_int => 464,
        hdr_blk: *mut u32 => 468,
        ngranules: *mut u32 => 472,
        gcap: *mut u32 => 476,
        total_rows: *mut u64 => 480,
        dir: *mut *mut CGranuleDesc => 488,
        tix: *mut *mut CTidIndexEntry => 496,
        tid_end: *mut *mut u32 => 504,
        zones: *mut *mut CZone => 512,
        range_zones: *mut CPartBuf => 520,
        range_types: *mut *const u32 => 544,
        tstride: *mut CPartBuf => 552,
        tstride_off: *mut *mut u32 => 576,
        excs: *mut CPartBuf => 584,
        vers: *mut CPartBuf => 608,
        unfrozen: *mut bool => 632,
        pmin: *mut u64 => 640,
        pmax: *mut u64 => 648,
        tid_min: *mut u64 => 656,
        tid_max: *mut u64 => 664,
        want_preagg: *mut bool => 672,
        pa: *mut *mut c_void => 680,
        derived: *mut *mut c_void => 688,
        pa_cap: *mut u32 => 696,
        col_stats: *mut *mut c_void => 704,
        mstats: *mut *mut c_void => 712,
        daymask: *mut *mut c_void => 720,
        agg_totals: *mut *mut c_void => 728,
        km_spec: *mut c_void => 736,
        has_km_spec: *mut bool => 754,
        km_builder: *mut *mut c_void => 760,
        km_broken: *mut bool => 768,
        want_skip: *mut bool => 1120,
        has_explicit_skip: *mut bool => 1121,
        skip_tab: *mut *mut u64 => 1128,
        skip_tab_gen: *mut *mut u32 => 1136,
        skip_tri_tab: *mut *mut u32 => 1152,
        skip_tris: *mut *mut u32 => 1160,
        skip_sidx: *mut *mut c_int => 1184,
        want_point: *mut bool => 1208,
        pt_mem_cap: *mut usize => 1488,
        kll: *mut *mut c_void => 1496,
        kll_cols: *mut u8 => 1504,
        has_kll: *mut bool => 3556,
        uniq_filter: *mut *mut c_void => 3560,
        kmin: *mut [u8; SIFT_BOUND_BYTES] => 3568,
        kmax: *mut [u8; SIFT_BOUND_BYTES] => 3608,
        has_kmin: *mut bool => 3648,
        tmin: *mut [i64; SIFT_MANIFEST_TIME_COLS] => 3656,
        tmax: *mut [i64; SIFT_MANIFEST_TIME_COLS] => 3672,
        time_flags: *mut u32 => 3688,
        ended: *mut *mut CPendDelRec => 3696,
        nended: *mut c_int => 3704,
        ended_cap: *mut c_int => 3708,
    );
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[inline]
pub unsafe fn f2rel_spec(f: *const CF2Rel) -> *const CPartSpec {
    // SAFETY: `spec` is at offset 136 in `SiftF2Rel`.
    unsafe { f.cast::<u8>().add(136).cast::<CPartSpec>() }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[inline]
pub unsafe fn f2rel_time_unit0(f: *const CF2Rel) -> i32 {
    // SAFETY: `time_unit` is an `int[4]` at offset 104 in `SiftF2Rel`.
    unsafe { *f.cast::<u8>().add(104).cast::<i32>() }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[inline]
pub unsafe fn col_in_set_promo(col: *mut CColIn, promo: *const CColPromo) {
    // SAFETY: `promo` is a pointer at offset 112 in `SiftColIn`.
    unsafe { *col.cast::<u8>().add(112).cast::<*const CColPromo>() = promo };
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[inline]
pub unsafe fn shared_dict_count(shared: *const CBuildSharedCodecs, c: usize) -> u32 {
    // SAFETY: `dicts` is at offset 16 in `SiftBuildSharedCodecs`; `SiftDictEnc.n` is at offset 0.
    unsafe {
        let dicts = *shared.cast::<u8>().add(16).cast::<*const *const c_void>();
        let d = *dicts.add(c);
        *d.cast::<u32>()
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[inline]
pub unsafe fn shared_dicts(shared: *const CBuildSharedCodecs) -> *const *const c_void {
    // SAFETY: `dicts` is at offset 16 in `SiftBuildSharedCodecs`.
    unsafe { *shared.cast::<u8>().add(16).cast::<*const *const c_void>() }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[inline]
pub unsafe fn shared_promos(shared: *const CBuildSharedCodecs) -> *const CColPromo {
    // SAFETY: `promos` is at offset 32 in `SiftBuildSharedCodecs`.
    unsafe { *shared.cast::<u8>().add(32).cast::<*const CColPromo>() }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[inline]
pub unsafe fn shared_npromo(shared: *const CBuildSharedCodecs) -> c_int {
    // SAFETY: `npromo` is at offset 40 in `SiftBuildSharedCodecs`.
    unsafe { *shared.cast::<u8>().add(40).cast::<c_int>() }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[inline]
pub unsafe fn shared_codecs_fsst(shared: *const CBuildSharedCodecs) -> *const *const c_void {
    // SAFETY: `codecs` is at offset 48, `SiftPartCodecs.fsst` is at offset 16.
    unsafe {
        let codecs = *shared.cast::<u8>().add(48).cast::<*const u8>();
        *codecs.add(16).cast::<*const *const c_void>()
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[inline]
pub unsafe fn shared_codecs_cdict(shared: *const CBuildSharedCodecs) -> *const *const c_void {
    // SAFETY: `codecs` is at offset 48, `SiftPartCodecs.cdict` is at offset 24.
    unsafe {
        let codecs = *shared.cast::<u8>().add(48).cast::<*const u8>();
        *codecs.add(24).cast::<*const *const c_void>()
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[inline]
pub unsafe fn shared_int_card(shared: *const CBuildSharedCodecs) -> *const c_void {
    // SAFETY: `int_card` is at offset 56 in `SiftBuildSharedCodecs`.
    unsafe { *shared.cast::<u8>().add(56).cast::<*const c_void>() }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[inline]
pub unsafe fn shared_has_preagg_plan(shared: *const CBuildSharedCodecs) -> bool {
    // SAFETY: `has_preagg_plan` is at offset 64 in `SiftBuildSharedCodecs`.
    unsafe { *shared.cast::<u8>().add(64).cast::<bool>() }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[inline]
pub unsafe fn shared_preagg_plan(shared: *const CBuildSharedCodecs) -> *const c_void {
    // SAFETY: `preagg_plan` is at offset 72 in `SiftBuildSharedCodecs`.
    unsafe { shared.cast::<u8>().add(72).cast::<c_void>() }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[inline]
pub unsafe fn shared_dictsec(shared: *const CBuildSharedCodecs) -> (bool, CPartBuf) {
    // SAFETY: `dictsec` is at offset 13560, `has_dictsec` at 13584.
    unsafe {
        let has = *shared.cast::<u8>().add(13584).cast::<bool>();
        let buf = *shared.cast::<u8>().add(13560).cast::<CPartBuf>();
        (has, buf)
    }
}
