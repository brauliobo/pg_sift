use crate::types::{CSiftColDeltaGranMap, CSiftXlog};
use core::ffi::{c_char, c_int, c_void};
use sift_abi::ffi::CSiftExtent;
use sift_abi::{HostMemCtx, HostRel};
use sift_pg_base::zero::FromZeros;
pub use sift_table_f2::manifest_abi_types::{
    CSiftColDeltaLast, CSiftColDeltaMove, CSiftColDeltaPageData, CSiftColDeltaPolicyIn, CSiftColDeltaTarget,
    CSiftColDeltaVerdict, CSiftF2Counts, CSiftTailShrinkResult,
};
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColDeltaChain {
    pub npages: c_int,
    pub arena: *mut u8,
    pub blks: *mut u32,
    pub ndir: c_int,
    pub dir_blks: *mut u32,
    pub nchain: c_int,
}
sift_pg_base::from_zeros!(CSiftColDeltaChain);
const _: () = assert!(core::mem::size_of::<crate::types::CSiftColDeltaPageData>() == 64);
pub type SiftCdGroupCellFn = unsafe extern "C" fn(
    leaf_idx: u16,
    kind: u32,
    is_elem: bool,
    elem_idx: u32,
    elem_count: u32,
    cell: *const sift_pg_base::abi::sift_types::CSiftCell,
    ctx: *mut c_void,
);
#[repr(C)]
#[derive(Debug)]
pub struct CSiftColDeltaCollector {
    pub v: *mut crate::types::Collected,
    pub n: u64,
    pub cap: u64,
    pub seq: u32,
    pub cur_cut: u64,
    pub tid_bloom: u64,
    pub strs: *mut crate::types::StrChunk,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColDeltaPartMap {
    pub part_gen: u64,
    pub dirty_attnum_bloom: u64,
    pub dirty_tid_bloom: u64,
    pub delta_cut: u64,
    pub ngranules: u32,
    pub ndirty_granules: u32,
    pub granule_dirty_bits: *mut u64,
    pub grans: *mut CSiftColDeltaGranMap,
    pub patch_pool: *mut sift_pg_base::abi::sift_types::CSiftColDeltaPatch,
    pub npatches: u64,
    pub strpool: *mut u8,
    pub cx: *mut HostMemCtx,
    pub owners: [*mut c_void; 2],
    pub refcnt: u32,
    pub under: *mut CSiftColDeltaPartMap,
    pub nlayers: c_int,
    pub bytes: usize,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColDeltaPatchIter {
    pub n: c_int,
    pub at: [*const sift_pg_base::abi::sift_types::CSiftColDeltaPatch; crate::types::SIFT_COL_DELTA_MAP_LAYERS],
    pub end: [*const sift_pg_base::abi::sift_types::CSiftColDeltaPatch; crate::types::SIFT_COL_DELTA_MAP_LAYERS],
}
sift_pg_base::from_zeros!(CSiftColDeltaPatchIter);
impl CSiftColDeltaPatchIter {
    #[inline]
    pub fn next_patch<'a>(&mut self) -> Option<&'a sift_pg_base::abi::sift_types::CSiftColDeltaPatch> {
        let n = self.n.max(0) as usize;
        if n == 0 {
            return None;
        }
        unsafe {
            if n == 1 {
                if self.at[0] == self.end[0] {
                    return None;
                }
                let p = &*self.at[0];
                self.at[0] = self.at[0].add(1);
                return Some(p);
            }
            let mut best: Option<(i16, u16, *const sift_pg_base::abi::sift_types::CSiftColDeltaPatch)> = None;
            for i in 0..n {
                if self.at[i] != self.end[i] {
                    let cur = &*self.at[i];
                    let key = (cur.attnum, cur.row_ordinal);
                    if best.is_none_or(|(ba, br, _)| key < (ba, br)) {
                        best = Some((key.0, key.1, self.at[i]));
                    }
                }
            }
            let (ba, br, best_ptr) = best?;
            for i in 0..n {
                while self.at[i] != self.end[i] {
                    let cur = &*self.at[i];
                    if cur.attnum != ba || cur.row_ordinal != br {
                        break;
                    }
                    self.at[i] = self.at[i].add(1);
                }
            }
            Some(&*best_ptr)
        }
    }
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct Collected {
    pub granule: u32,
    pub seq: u32,
    pub cut: u64,
    pub p: sift_pg_base::abi::sift_types::CSiftColDeltaPatch,
}
pub const SIFT_COL_DELTA_MAP_LAYERS: usize = 4;
#[repr(C)]
#[derive(Debug)]
pub struct StrChunk {
    pub next: *mut StrChunk,
    pub left: usize,
    pub at: *mut u8,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColDeltaBatch {
    pub bytes: *mut u8,
    pub nbytes: u32,
    pub cap: u32,
    pub nentries: u16,
    pub page_flags: u16,
    pub dir_flags: u16,
    pub part_gen: u64,
    pub granule_lo: u32,
    pub granule_hi: u32,
    pub min_xid: u64,
    pub max_xid: u64,
    pub part_gen_bloom: u64,
    pub attnum_bloom: u64,
    pub tid_bloom: u64,
}
sift_pg_base::from_zeros!(CSiftColDeltaBatch);
impl Default for crate::types::CSiftColDeltaBatch {
    fn default() -> Self {
        FromZeros::new_zeroed()
    }
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftColDeltaCol {
    pub attnum: i16,
    pub kind: u32,
    pub cell: sift_pg_base::abi::sift_types::CSiftCell,
    pub key_absent: bool,
    pub group_replace: bool,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColDeltaRecs {
    pub p: *const u8,
    pub end: *const u8,
    pub rows: *const u8,
    pub rows_end: *const u8,
    pub bh: sift_f2_manifest::col_delta::SiftColDeltaEntryHdr,
    pub left: u32,
    pub prev_ord: u32,
    pub prev_tid: u64,
    pub ncols: i32,
    pub attnum: [i16; sift_pg_base::abi::consts_shared::SIFT_COL_DELTA_MAX_COLS_PER_REC],
    pub cflags: [u8; sift_pg_base::abi::consts_shared::SIFT_COL_DELTA_MAX_COLS_PER_REC],
    pub prev_i: [i64; sift_pg_base::abi::consts_shared::SIFT_COL_DELTA_MAX_COLS_PER_REC],
    pub prev_s: [*const u8; sift_pg_base::abi::consts_shared::SIFT_COL_DELTA_MAX_COLS_PER_REC],
    pub prev_slen: [u16; sift_pg_base::abi::consts_shared::SIFT_COL_DELTA_MAX_COLS_PER_REC],
    pub cols: [crate::types::CSiftColDeltaCol; sift_pg_base::abi::consts_shared::SIFT_COL_DELTA_MAX_COLS_PER_REC],
    pub hdrs_only: bool,
    pub buf: [u8; sift_pg_base::abi::consts_shared::SIFT_COL_DELTA_MAX_REC_BYTES],
}
sift_pg_base::from_zeros!(CSiftColDeltaRecs);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColDeltaRun {
    pub nrows: u32,
    pub nbytes: u32,
    pub prev_ord: u32,
    pub prev_tid: u64,
    pub first: sift_f2_manifest::col_delta::SiftColDeltaEntryHdr,
    pub attnum: [i16; sift_pg_base::abi::consts_shared::SIFT_COL_DELTA_MAX_COLS_PER_REC],
    pub cflags: [u8; sift_pg_base::abi::consts_shared::SIFT_COL_DELTA_MAX_COLS_PER_REC],
    pub prev_i: [i64; sift_pg_base::abi::consts_shared::SIFT_COL_DELTA_MAX_COLS_PER_REC],
    pub prev_soff: [i32; sift_pg_base::abi::consts_shared::SIFT_COL_DELTA_MAX_COLS_PER_REC],
    pub prev_slen: [u16; sift_pg_base::abi::consts_shared::SIFT_COL_DELTA_MAX_COLS_PER_REC],
    pub rows: [u8; sift_pg_base::abi::consts_shared::SIFT_COL_DELTA_MAX_REC_BYTES],
    pub single: [u8; sift_pg_base::abi::consts_shared::SIFT_COL_DELTA_MAX_REC_BYTES],
}
sift_pg_base::from_zeros!(CSiftColDeltaRun);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColDeltaStage {
    pub items: *mut crate::types::CSiftStageColDelta,
    pub records: *mut HostMemCtx,
    pub n: i32,
    pub cap: i32,
    pub bytes: u64,
    pub sub_items: i32,
    pub part_bytes_tab: *mut c_void,
    pub part_bytes_cap: u32,
    pub part_bytes_n: u32,
    pub tids: *mut u64,
    pub tids_cap: u32,
    pub tids_n: u32,
    pub flushing: bool,
    /// The outermost subtransaction of the changes that a flush began to move to new row versions and did not finish, or 0.
    pub half_moved: u32,
}
sift_pg_base::from_zeros!(CSiftColDeltaStage);
#[cfg(feature = "host-pg")]
impl CSiftColDeltaStage {
    #[inline]
    pub fn items_slice(&self) -> &[crate::types::CSiftStageColDelta] {
        unsafe { sift_pg_base::guard::opt_slice(self.items, self.n.max(0) as usize) }
    }
    #[inline]
    pub fn items_slice_mut(&mut self) -> &mut [crate::types::CSiftStageColDelta] {
        unsafe { sift_pg_base::guard::opt_slice_mut(self.items, self.n.max(0) as usize) }
    }
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftStageColDelta {
    pub part_id: u64,
    pub manifest_gen: u64,
    pub anchor_tid: u64,
    pub key_lo: [u8; sift_f2_manifest::bounds::SIFT_BOUND_BYTES],
    pub subxid: u32,
    pub rec: *mut u8,
}
pub const SIFT_CDCOL_KIND_SHIFT: u8 = 1;
/// C-ABI mirror of `SiftFsmStats` (`src/core/f2/meta.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftFsmStats {
    pub class_blocks: [u64; sift_f2_fsm::wire::SIFT_FSM_NCLASSES],
    pub class_extents: [u32; sift_f2_fsm::wire::SIFT_FSM_NCLASSES],
    pub meta_free: u64,
    pub meta_total: u64,
    pub struct_pending_blocks: u64,
    pub meta_idle: u64,
    pub quarantine_blocks: u64,
    pub tail_blocks: u64,
    pub quarantine_extents: u32,
    pub pages: u32,
}
impl From<sift_f2_fsm::FsmStats> for crate::types::CSiftFsmStats {
    fn from(s: sift_f2_fsm::FsmStats) -> Self {
        Self {
            class_blocks: s.class_blocks,
            class_extents: s.class_extents,
            meta_free: s.meta_free,
            meta_total: s.meta_total,
            struct_pending_blocks: s.struct_pending_blocks,
            meta_idle: s.meta_idle,
            quarantine_blocks: s.quarantine_blocks,
            tail_blocks: s.tail_blocks,
            quarantine_extents: s.quarantine_extents,
            pages: s.pages,
        }
    }
}
/// C-ABI mirror of `SiftPartTailView` (`src/core/f2/meta.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPartTailView {
    pub tail_blk: u32,
    pub tail_gen: u64,
    pub tail_seq: u64,
    pub tail_ver: u16,
    pub l0_head: u32,
    pub l0_pages: u32,
    pub l0_rows: u64,
    pub pd_head: u32,
    pub pd_pages: u32,
    pub pd_recs: u64,
    pub col_delta: sift_f2_manifest::wire::SiftColDeltaAnchor,
    pub l0_bounds: sift_f2_manifest::wire::SiftL0Bounds,
    pub tail_backed: bool,
    pub has_col_delta: bool,
    pub cd_entries: *mut c_void,
    pub ncd_entries: i32,
    pub cd_cov: *mut c_void,
    pub ncd_cov: u32,
    pub cd_cov_complete: bool,
    pub cd_mask: u32,
}
sift_pg_base::from_zeros!(CSiftPartTailView);
impl crate::types::CSiftPartTailView {
    pub fn none(tail_backed: bool) -> Self {
        Self {
            tail_blk: sift_abi::pg::INVALID_BLOCK_NUMBER,
            tail_gen: 0,
            tail_seq: 0,
            tail_ver: 0,
            l0_head: sift_abi::pg::INVALID_BLOCK_NUMBER,
            l0_pages: 0,
            l0_rows: 0,
            pd_head: sift_abi::pg::INVALID_BLOCK_NUMBER,
            pd_pages: 0,
            pd_recs: 0,
            col_delta: sift_f2_manifest::wire::SiftColDeltaAnchor::none(),
            l0_bounds: sift_f2_manifest::wire::SiftL0Bounds::default(),
            tail_backed,
            has_col_delta: false,
            cd_entries: core::ptr::null_mut(),
            ncd_entries: 0,
            cd_cov: core::ptr::null_mut(),
            ncd_cov: 0,
            cd_cov_complete: false,
            cd_mask: 0,
        }
    }
    pub fn to_core(&self) -> sift_f2_manifest::part_tail::PartTailView {
        sift_f2_manifest::part_tail::PartTailView::from(self)
    }
}
impl From<sift_f2_manifest::part_tail::PartTailView> for crate::types::CSiftPartTailView {
    fn from(tv: sift_f2_manifest::part_tail::PartTailView) -> Self {
        let mut out = Self::none(tv.tail_backed);
        out.tail_blk = tv.tail_blk.as_u32();
        out.tail_gen = tv.tail_gen;
        out.tail_seq = tv.tail_seq;
        out.tail_ver = tv.tail_ver;
        out.l0_head = tv.l0_head.as_u32();
        out.l0_pages = tv.l0_pages;
        out.l0_rows = tv.l0_rows;
        out.pd_head = tv.pd_head.as_u32();
        out.pd_pages = tv.pd_pages;
        out.pd_recs = tv.pd_recs;
        out.col_delta = tv.col_delta;
        out.l0_bounds = tv.l0_bounds;
        out.has_col_delta = tv.has_col_delta;
        out
    }
}
impl From<&crate::types::CSiftPartTailView> for sift_f2_manifest::part_tail::PartTailView {
    fn from(v: &crate::types::CSiftPartTailView) -> Self {
        Self {
            tail_backed: v.tail_backed,
            has_col_delta: v.has_col_delta,
            tail_blk: sift_host::BlockNo::new(v.tail_blk),
            l0_head: sift_host::BlockNo::new(v.l0_head),
            pd_head: sift_host::BlockNo::new(v.pd_head),
            tail_gen: v.tail_gen,
            tail_seq: v.tail_seq,
            tail_ver: v.tail_ver,
            l0_pages: v.l0_pages,
            l0_rows: v.l0_rows,
            pd_pages: v.pd_pages,
            pd_recs: v.pd_recs,
            col_delta: v.col_delta,
            l0_bounds: v.l0_bounds,
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_manifest_publish_unlock(publish: crate::types::CSiftManifestPublish) {
    if !publish.lock.is_null() {
        unsafe {
            let hold = (&raw const sift_pg_sys::pg::InterruptHoldoffCount).cast_mut();
            hold.write(hold.read().max(publish.holdoff));
            sift_pg_sys::pg::LWLockRelease(publish.lock.cast());
        }
    }
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftManifestEdit {
    pub part_id: u64,
    pub key_lo: *const u8,
    pub drop_gens: *const u64,
    pub ndrop: c_int,
    pub add_parts: *const sift_f2_manifest::wire::SiftPartDesc,
    pub nadd: c_int,
    pub key_sig: u32,
    pub update_parts: *const sift_f2_manifest::wire::SiftPartDesc,
    pub nupdate: c_int,
    pub expect_parts: *const sift_f2_manifest::wire::SiftPartDesc,
    pub new_l0_slab_blk: u32,
    pub new_l0_pages: u32,
    pub new_l0_rows: u64,
    pub set_l0_slab: bool,
    pub set_l0_bounds: bool,
    pub new_l0_bounds: sift_f2_manifest::wire::SiftL0Bounds,
    pub new_pend_del_blk: u32,
    pub new_pend_del_pages: u32,
    pub new_pend_del_recs: u64,
    pub set_pend_del: bool,
    pub relist: bool,
    pub set_col_delta: bool,
    pub new_col_delta: sift_f2_manifest::wire::SiftColDeltaAnchor,
    pub release: *const CSiftExtent,
    pub nrelease: c_int,
    pub struct_release: *const u32,
    pub nstruct_release: c_int,
    pub update_scopes: *const sift_f2_manifest::wire::SiftManifestScopeRef,
    pub nupdate_scopes: c_int,
    pub expect_scopes: *const sift_f2_manifest::wire::SiftManifestScopeRef,
    pub scope_applied: *mut bool,
    pub committed: *mut bool,
    pub relist_scopes: bool,
    pub set_tier: *const sift_f2_manifest::wire::SiftTierPartRef,
    pub nset_tier: c_int,
    pub drop_tier_gens: *const u64,
    pub ndrop_tier: c_int,
}
sift_pg_base::from_zeros!(CSiftManifestEdit);
impl Default for crate::types::CSiftManifestEdit {
    fn default() -> Self {
        FromZeros::new_zeroed()
    }
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftManifestPublish {
    pub lock: *mut sift_pg_base::sys::pg::LWLock,
    pub holdoff: u32,
    pub _pad: u32,
}
impl Default for crate::types::CSiftManifestPublish {
    fn default() -> Self {
        Self { lock: core::ptr::null_mut(), holdoff: 0, _pad: 0 }
    }
}
const _: () = assert!(core::mem::size_of::<crate::types::CSiftManifestPublish>() == 16);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftManifestWalk {
    pub rel: *mut HostRel,
    pub inl: *mut sift_f2_manifest::wire::SiftPartitionEntry,
    pub ninl: c_int,
    pub root: u32,
    pub level: c_int,
    pub _pad: u32,
    pub version: u64,
    pub npartitions: u32,
    pub _pad2: u32,
}
impl Default for crate::types::CSiftManifestWalk {
    fn default() -> Self {
        Self {
            rel: core::ptr::null_mut(),
            inl: core::ptr::null_mut(),
            ninl: 0,
            root: sift_abi::pg::INVALID_BLOCK_NUMBER,
            level: 0,
            _pad: 0,
            version: 0,
            npartitions: 0,
            _pad2: 0,
        }
    }
}
const _: () = assert!(core::mem::size_of::<crate::types::CSiftManifestWalk>() == 48);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftSourceCursor {
    pub next: u32,
    pub _pad0: u32,
    pub generation: u64,
    pub ordinal: u32,
    pub _pad1: u32,
    pub chain: crate::types::CSiftWalk,
    pub reads: u64,
    pub peak: usize,
    pub checkpoint: bool,
    pub _pad2: [u8; 7],
    pub image: *mut u8,
    pub offset: u16,
    pub _pad3: [u8; 2],
    pub depth: c_int,
    pub add: c_int,
    pub _pad4: u32,
    pub deltas:
        [sift_f2_manifest::partlist_stream::SourceDeltaInfo; sift_f2_manifest::wire::SIFT_PARTLIST_DELTA_MAX_DEPTH + 4],
}
sift_pg_base::from_zeros!(CSiftSourceCursor);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftSourcePage {
    pub first: u32,
    pub n: u32,
    pub parts: [sift_f2_manifest::wire::SiftPartDesc; 16],
}
sift_pg_base::from_zeros!(CSiftSourcePage);
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftStructRead {
    pub rel: *mut HostRel,
    pub meta: i32,
    pub holdoff: u32,
    pub outer: *mut CSiftStructRead,
}
sift_pg_base::from_zeros!(CSiftStructRead);
const _: () = assert!(core::mem::size_of::<crate::types::CSiftStructRead>() == 24);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftWalk {
    pub rel: *mut HostRel,
    pub what: *const c_char,
    pub steps: u64,
    pub bound: u64,
}
#[derive(Debug)]
pub struct StructReadGuard {
    pub inner: Box<crate::types::CSiftStructRead>,
}
impl crate::types::StructReadGuard {
    pub fn begin(rel: &HostRel) -> Result<Self, sift_host::SiftError> {
        let mut inner = Box::new(crate::types::CSiftStructRead {
            rel: core::ptr::null_mut(),
            meta: sift_abi::pg::INVALID_BUFFER,
            holdoff: 0,
            outer: core::ptr::null_mut(),
        });
        crate::host::struct_read_push_inner(rel, &mut inner, false)?;
        Ok(Self { inner })
    }
    pub fn lock(rel: &HostRel) -> Result<Self, sift_host::SiftError> {
        let mut inner = Box::new(crate::types::CSiftStructRead {
            rel: core::ptr::null_mut(),
            meta: sift_abi::pg::INVALID_BUFFER,
            holdoff: 0,
            outer: core::ptr::null_mut(),
        });
        crate::host::struct_read_push_inner(rel, &mut inner, true)?;
        Ok(Self { inner })
    }
    pub fn as_ref(&self) -> &crate::types::CSiftStructRead {
        &self.inner
    }
}
impl Drop for crate::types::StructReadGuard {
    fn drop(&mut self) {
        crate::host::struct_read_end_inner(&self.inner);
    }
}
pub type SiftF2PartitionFn = unsafe extern "C" fn(
    rel: *mut HostRel,
    entry: *const sift_f2_manifest::wire::SiftPartitionEntry,
    tail: *const crate::types::CSiftPartTailView,
    parts: *const sift_f2_manifest::wire::SiftPartDesc,
    nparts: c_int,
    arg: *mut c_void,
) -> bool;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftNewPageLog {
    pub index: *mut HostRel,
    pub x: CSiftXlog,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPartTailPageData {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub crc32c: u32,
    pub pad: u32,
    pub tail_seq: u64,
    pub l0_head: u32,
    pub l0_pages: u32,
    pub l0_rows: u64,
    pub pd_head: u32,
    pub pd_pages: u32,
    pub pd_recs: u64,
    pub col_delta: sift_f2_manifest::wire::SiftColDeltaAnchor,
    pub l0_bounds: sift_f2_manifest::wire::SiftL0Bounds,
}
const _: () = assert!(core::mem::size_of::<crate::types::CSiftPartTailPageData>() == crate::types::SIFT_PART_TAIL_SIZE);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftXlPartTailSet {
    pub pgen: u64,
    pub tail_seq: u64,
    pub part_id: u32,
    pub is_new: u8,
    pub pad: [u8; 3],
    pub l0_head: u32,
    pub l0_pages: u32,
    pub l0_rows: u64,
    pub pd_head: u32,
    pub pd_pages: u32,
    pub pd_recs: u64,
    pub col_delta: sift_f2_manifest::wire::SiftColDeltaAnchor,
    pub l0_bounds: sift_f2_manifest::wire::SiftL0Bounds,
}
sift_pg_base::from_zeros!(CSiftXlPartTailSet);
const _: () = assert!(core::mem::size_of::<crate::types::CSiftXlPartTailSet>() == 208);
pub const SIFT_PART_TAIL_SIZE: usize = 208;
pub type ManifestPartVisit = unsafe extern "C" fn(
    *mut sift_abi::HostRel,
    *const sift_f2_manifest::wire::SiftPartitionEntry,
    *const crate::types::CSiftPartTailView,
    u64,
    *mut core::ffi::c_void,
) -> bool;
