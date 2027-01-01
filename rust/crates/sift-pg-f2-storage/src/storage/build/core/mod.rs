pub use sift_abi::format::{SIFT_F2_FMT_2_4, SIFT_PAGE_PAYLOAD};
pub use sift_abi::pg::INVALID_BLOCK_NUMBER;
pub mod externs;
pub mod pg;
pub(crate) use self::externs::{
    bs_allocset_create, sift_r3_bs_derived_add_try, sift_r3_bs_derived_begin_try, sift_r3_bs_derived_finish_try,
    sift_r3_bs_fsm_alloc_meta_page_try, sift_r3_bs_fsm_release_try, sift_r3_bs_granule_rows,
    sift_r3_bs_granule_xid_bounds, sift_r3_bs_key_marks_aux_bytes, sift_r3_bs_part_inline_sec_bytes,
    sift_r3_bs_part_zones_time_bounds, sift_r3_bs_preagg_add_granule_try, sift_r3_bs_preagg_begin_try,
    sift_r3_bs_preagg_cell_counts_try, sift_r3_bs_release_one_part_quiet, sift_r3_bs_shred_reset_keys_try,
};
pub mod build;
pub mod commit;
pub mod par;
pub mod staging;
pub mod stream_finish;
pub mod stream_write;
pub mod validate;
pub use crate::abi::consts::INVALID_DSA_POINTER;
pub use crate::f2::consts::SIFT_MAX_PART_LEVEL;
use crate::f2::storage::abi::base::{CExtent, CGranuleDesc, CPartBuf, CPartDesc, CPendDelRec};
pub use crate::f2::storage::abi::consts::SIFT_TIER_COLD_L2;
use crate::f2::storage::abi::granule::CChunkRef;
use crate::f2::storage::codec::p1::{CBuildSharedCodecs, CF2Rel};
use crate::f2::storage::granule::part::write_abi::{CTidIndexEntry, CZone};
use crate::f2::storage::l0::rowbuf::SIFT_BOUND_BYTES;
use core::ffi::{c_int, c_void};
use sift_abi::HostRel;
use sift_f2_l0::rows::{ClusterGate, Rows};
pub const SIFT_STREAM_EXTENT_BLKS: u32 = 1024;
pub const SIFT_STREAM_STAGE_BYTES: usize = 512 * 1024;
pub const STREAM_KEEP_BUF_BYTES: u64 = 8 << 20;
pub use crate::f2::consts::{
    SIFT_AUX_KLL_FULL_ROWS, SIFT_AUX_KLL_MIN_ROWS, SIFT_AUX_KLL_SMALL_K, SIFT_AUX_SKIP_MIN_ROWS,
};
pub use crate::f2::consts::{
    SIFT_INLINE_EXTENT_RESERVE, SIFT_PART_HDR_SIZE, SIFT_SCOPEREF_ACTIVE, SIFT_SCOPEREF_PREBUILT,
};
pub use crate::f2::storage::abi::consts::SIFT_POINT_MIN_ROWS;
pub use crate::f2::storage::abi::consts::SIFT_PREAGG_PLAN_SIZE;
pub use crate::f2::storage::abi::consts::SIFT_PT_DATA;
pub use crate::f2::storage::abi::consts::{GRANULE_FRAME_ROWS, SIFT_PARTHDR_VERSION_2_3};
pub use crate::f2::storage::abi::consts::{
    SIFT_PACKED_SLOT_MAX_BYTES, SIFT_SKIP_DECL_TRIGRAM, SIFT_SKIP_NKINDS, SIFT_TRIGRAM_SATURATE, SKIP_TAB_N,
};
pub const SIFT_KLL_COLS_SIZE: usize = 2052;
pub use crate::f2::storage::abi::consts::SIFT_MANIFEST_TIME_COLS;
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
sift_pg_base::from_zeros!(CManifestEdit);
const _: () = assert!(core::mem::size_of::<CBuildRange>() == 48);
const _: () = assert!(core::mem::size_of::<CBuildRangeOut>() == 360);
const _: () = assert!(core::mem::size_of::<CManifestEdit>() == 384);
#[repr(C)]
#[derive(Debug)]
pub(crate) struct StreamWriter<'a> {
    pub(super) granule_rows: usize,
    pub(super) rel: *mut HostRel,
    pub(crate) rel_info: *const CF2Rel,
    pub(super) part_id: u32,
    pub(super) part_gen: u64,
    pub(super) level: u16,
    pub(super) tier: c_int,
    pub(super) budget: usize,
    pub(super) shared: Option<&'a CBuildSharedCodecs>,
    pub(super) cx: *mut sift_abi::HostMemCtx,
    pub(super) granule_cx: *mut sift_abi::HostMemCtx,
    pub(super) gbuf: *mut Rows,
    pub(super) gbuf_str_bytes: u64,
    pub(super) granule_enc: CPartBuf,
    pub(super) chunk_bodies: *mut CPartBuf,
    pub(super) chunk_refs: *mut CChunkRef,
    pub(super) granule_bytes: u64,
    pub(super) dcodes: *mut CPartBuf,
    pub(super) dict_seen: *mut *mut u64,
    pub(super) cluster_gate: ClusterGate,
    pub(super) stream_buf: CPartBuf,
    pub(super) streaming_started: bool,
    pub(super) split_epochs: bool,
    pub(super) extents: *mut CExtent,
    pub(super) nextents: c_int,
    pub(super) ext_cap: c_int,
    pub(super) cur_ext: CExtent,
    pub(super) cur_ext_blk: u32,
    pub(super) bulk_run: Option<core::ptr::NonNull<crate::manifest::rt::bulk::CSiftBulkRun>>,
    pub(super) fallback_w: crate::manifest::rt::bulk::CSiftPartBulkWriter,
    pub(super) fallback_open: bool,
    pub(super) stream_off: u64,
    pub(super) gdata_bytes: u64,
    pub(super) gdata_comp_bytes: u64,
    pub(super) pages_written: u64,
    pub(super) est_rows: u64,
    pub(super) est_pages: u64,
    pub(super) extra_part_flags: u32,
    pub(super) extlist_blk: u32,
    pub(super) extlist_n: c_int,
    pub(super) hdr_blk: u32,
    pub(super) ngranules: u32,
    pub(super) gcap: u32,
    pub(super) total_rows: u64,
    pub(super) dir: *mut CGranuleDesc,
    pub(super) tix: *mut CTidIndexEntry,
    pub(super) tid_end: *mut u32,
    pub(super) zones: *mut CZone,
    pub(super) range_zones: CPartBuf,
    pub(super) range_types: *const u32,
    pub(super) tstride: CPartBuf,
    pub(super) tstride_off: *mut u32,
    pub(super) excs: CPartBuf,
    pub(super) vers: CPartBuf,
    pub(super) unfrozen: bool,
    pub(super) pmin: u64,
    pub(super) pmax: u64,
    pub(super) tid_min: u64,
    pub(super) tid_max: u64,
    pub(super) want_preagg: bool,
    pub(super) pa: *mut c_void,
    pub(super) derived: *mut c_void,
    pub(super) pa_cap: u32,
    pub(super) col_stats: *mut c_void,
    pub(super) mstats: *mut c_void,
    pub(super) daymask: *mut c_void,
    pub(super) agg_totals: *mut c_void,
    pub(super) km_spec: crate::storage::part::marks::CKeySpec,
    pub(super) has_km_spec: bool,
    pub(super) km_builder: *mut crate::storage::meta::key_marks::SiftKeyMarksBuilder,
    pub(super) km_broken: bool,
    pub(super) has_prev_km: bool,
    pub(super) prev_km: [crate::storage::part::marks::CKeyVal; 8],
    pub(super) prev_km_buf: CPartBuf,
    pub(super) want_skip: bool,
    pub(super) has_explicit_skip: bool,
    pub(super) skip_tab: *mut u64,
    pub(super) skip_tab_gen: *mut u32,
    pub(super) skip_gen: u32,
    pub(super) skip_tri_tab: *mut u32,
    pub(super) skip_tris: *mut u32,
    pub(super) skip_streams: *mut super::stream::CSkipStreamCol,
    pub(super) nskip_streams: c_int,
    pub(super) skip_cap: c_int,
    pub(super) skip_sidx: *mut c_int,
    pub(super) skip_filter_bytes: u64,
    pub(super) skip_explicit_bytes: u64,
    pub(super) want_point: bool,
    pub(super) point_inited: bool,
    pub(super) pt_cols: [super::stream::CPointStreamCol; super::stream::SIFT_POINT_MAX_COLS],
    pub(super) npt_cols: c_int,
    pub(super) pt_mem_used: usize,
    pub(super) pt_mem_cap: usize,
    pub(super) kll: *mut c_void,
    pub(super) kll_cols: [u32; SIFT_KLL_COLS_SIZE / 4],
    pub(super) has_kll: bool,
    pub(super) uniq_filter: Option<Box<crate::storage::build::granule_hooks::UniqFilterBuild<'a>>>,
    pub(super) kmin: [u8; SIFT_BOUND_BYTES],
    pub(super) kmax: [u8; SIFT_BOUND_BYTES],
    pub(super) has_kmin: bool,
    pub(super) tmin: [i64; SIFT_MANIFEST_TIME_COLS],
    pub(super) tmax: [i64; SIFT_MANIFEST_TIME_COLS],
    pub(super) time_flags: u32,
    pub(super) ended: *mut CPendDelRec,
    pub(super) nended: c_int,
    pub(super) ended_cap: c_int,
}
sift_pg_base::from_zeros!(StreamWriter<'_>);
const _: () = {
    assert!(size_of::<StreamWriter<'_>>() == 3712);
    assert!(core::mem::offset_of!(StreamWriter<'_>, shared) == 56);
    assert!(core::mem::offset_of!(StreamWriter<'_>, cluster_gate) == 160);
    assert!(core::mem::offset_of!(StreamWriter<'_>, fallback_w) == 248);
    assert!(core::mem::offset_of!(StreamWriter<'_>, gdata_bytes) == 416);
    assert!(core::mem::offset_of!(StreamWriter<'_>, ngranules) == 472);
    assert!(core::mem::offset_of!(StreamWriter<'_>, km_spec) == 736);
    assert!(core::mem::offset_of!(StreamWriter<'_>, prev_km) == 776);
    assert!(core::mem::offset_of!(StreamWriter<'_>, want_skip) == 1120);
    assert!(core::mem::offset_of!(StreamWriter<'_>, skip_streams) == 1168);
    assert!(core::mem::offset_of!(StreamWriter<'_>, pt_cols) == 1216);
    assert!(core::mem::offset_of!(StreamWriter<'_>, kll_cols) == 1504);
    assert!(core::mem::offset_of!(StreamWriter<'_>, ended) == 3696);
};
sift_pg_base::from_zeros!(CBuildRangeOut);
