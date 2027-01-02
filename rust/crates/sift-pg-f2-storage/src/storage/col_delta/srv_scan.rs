use super::view::{GranuleDeltas, PartDeltas};
use crate::f2::manifest::col_delta::CSiftColDeltaChain;
use crate::f2::manifest::col_delta::chain::sift_col_delta_chain_free;
use crate::f2::manifest::col_delta_idx::patch::exports::{
    sift_rs_cdi_exceptions, sift_rs_cdi_patch_granule_att, sift_rs_cdi_schema_parent,
};
use crate::f2::manifest::col_delta_idx::patch::sift_rs_cdi_remap_tids;
use crate::f2::manifest::col_delta_idx::remap::{ColDeltaRemap, sift_rs_cd_remap_build};
use crate::f2::manifest::col_delta_idx::{CColView, CSiftCdRemapMap};
use crate::f2::manifest::col_delta_overlay::iter::sift_rs_col_delta_part_map_free;
use crate::f2::manifest::col_delta_overlay::map::{build_map, sift_rs_col_delta_part_map_take};
use crate::f2::manifest::col_delta_overlay::{
    CSiftColDeltaGranMap, CSiftColDeltaPartMap, sift_col_delta_collector_free, sift_rs_col_delta_collector_new,
};
use crate::f2::manifest::col_delta_types::CSiftColDeltaTarget;
use crate::f2::storage::abi::base::{CColDef, CColPred, CGranuleDesc, CVariantExcSummary};
use crate::f2::storage::abi::structs::{
    CSiftColSchema, CSiftF2PartPin, CSiftPart, CSiftPartTailView, CSiftPartitionEntry,
};
use crate::f2::storage::col_delta::remap::committed_or_current_cb;
use crate::f2::storage::col_delta::{
    CCdOps, CCdPrune, CCdScanInfo, CD_PARTENTRY_HAS_COL_DELTA, CXidCache, cd_corrupt, run_pg, run_pg_out,
    sift_cd_pg_chain_load_try, sift_cd_pg_col_delta_point_try, sift_cd_pg_col_info, sift_cd_pg_point_row_read_try,
    sift_cd_pg_scan_info, sift_cd_pg_scan_set_cd, sift_cd_pg_vis_inserted, sift_cd_pg_xid_cache_init,
    sift_r3_host_alloc_exact_cx,
};
use crate::f2::storage::common::pg_mcxt_delete;
use crate::f2::storage::root::trampolines::sift_f2_pin_exc;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::col::{SIFT_COL_CMP_EQ as ABI_COLOP_EQ, SIFT_COLS_INT};
use sift_f2_agg::col_delta::srv_validate::find_unique_point_row;
use sift_host::SiftError;
use sift_pg_base::pg::RelFields as _;
use sift_pg_base::pg::pg_try_call;
use sift_pg_base::pg::{McxtOps as _, McxtRef};
use sift_pg_base::zero::FromZeros;
const PHASE_PATCH_OPEN: i32 = 53;
const COL_CMP_EQ_I32: c_int = ABI_COLOP_EQ as i32;
/// C-ABI mirror of `SiftCdiMapSlot` (`src/col/granule/filter.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftCdiMapSlot {
    pub part_id: u64,
    pub part_gen: u64,
    pub built: bool,
    pub _pad0: [u8; 7],
    pub map: *mut CSiftColDeltaPartMap,
    pub cx: *mut sift_abi::HostMemCtx,
}
#[repr(C)]
struct SiftCdiScan {
    xc: CXidCache,
    pruned_leaf: *mut bool,
    own: CSiftCdiMapSlot,
}
sift_pg_base::from_zeros!(SiftCdiScan);
pub(super) unsafe extern "C" fn snapshot_sees_cb(ctx: *mut c_void, xmin: u32, cid: u32) -> bool {
    unsafe { sift_cd_pg_vis_inserted(ctx.cast(), xmin, cid) }
}

pub(crate) fn remap_load_ops_impl<'a>(
    cx: McxtRef<'a>,
    rel: &HostRel,
    entry: &CSiftPartitionEntry,
    tv: Option<&CSiftPartTailView>,
    snap_manifest_ver: u64,
    visible: impl FnMut(u32, u32) -> Result<bool, SiftError>,
) -> Result<Option<ColDeltaRemap<'a>>, SiftError> {
    let mut chain: CSiftColDeltaChain = FromZeros::new_zeroed();
    if !sift_cd_pg_chain_load_try(rel, entry, tv, None, snap_manifest_ver, false, 0, &mut chain)? {
        return Ok(None);
    }
    // SAFETY: `chain` was loaded above and is freed immediately after building the remap.
    unsafe {
        let result = sift_rs_cd_remap_build(cx, &chain, visible);
        sift_col_delta_chain_free(&mut chain);
        result
    }
}
pub(crate) fn cdi_remap_load_inner<'a>(
    cx: McxtRef<'a>,
    rel: &HostRel,
    entry: &CSiftPartitionEntry,
    tv: Option<&CSiftPartTailView>,
    snap_manifest_ver: u64,
) -> Result<Option<ColDeltaRemap<'a>>, SiftError> {
    if !rel.is_index() {
        return Ok(None);
    }
    remap_load_ops_impl(cx, rel, entry, tv, snap_manifest_ver, |xmin, cid| {
        // SAFETY: `committed_or_current_cb` checks xid status without retaining pointers.
        pg_try_call(|| committed_or_current_cb(ptr::null_mut(), xmin, cid))
    })
}
pub extern "C" fn sift_cdi_remap_load(
    rel: Option<&HostRel>,
    entry: Option<&CSiftPartitionEntry>,
    tv: Option<&CSiftPartTailView>,
    snap_manifest_ver: u64,
) -> *mut CSiftCdRemapMap {
    let (Some(open), Some(entry)) = (rel, entry) else { return ptr::null_mut() };
    run_pg_out(Some(open), ptr::null_mut(), || {
        cdi_remap_load_inner(
            unsafe { McxtRef::from_raw(sift_pg_base::pg::xact::current_context()) },
            open,
            entry,
            tv,
            snap_manifest_ver,
        )
        .map(|map| map.map_or(ptr::null_mut(), |m| m.leak()))
    })
}

#[derive(Copy, Clone)]
struct CdPageRef {
    blkno: u32,
    part_gen: u64,
}

fn cd_page_err(
    rel: &HostRel,
    pid: u64,
    head_blkno: u32,
    stamp: u64,
    snap_manifest_ver: u64,
    why: &core::ffi::CStr,
) -> SiftError {
    if crate::manifest::rt::io_meta::sift_standby_recycled(rel, head_blkno, stamp, snap_manifest_ver) {
        super::cd_serial_err(rel, true, pid)
    } else {
        cd_corrupt(rel, why, pid, true)
    }
}

/// Bounded streaming column-delta remap view for `f2_bulkdelete`.
///
/// Streams the column-delta chain one 8 KB page at a time and retains only entries whose latest
/// visible `new_tid` matches the current delete batch (O(batch) memory, independent of total updates).
type FxMap<K, V> = std::collections::HashMap<K, V, sift_abi::hash::FxBuildHasher>;
type FxSet<K> = std::collections::HashSet<K, sift_abi::hash::FxBuildHasher>;

pub(crate) struct CdRemapBatch<'a> {
    rel: &'a HostRel,
    part_id: u64,
    snap_manifest_ver: u64,
    head_blkno: u32,
    anchor_stamp: u64,
    pages: Vec<CdPageRef>,
    moved_parts: FxSet<u64>,
    by_part: FxMap<u64, Vec<crate::f2::manifest::col_delta_idx::CSiftCdRemap>>,
}

impl<'a> CdRemapBatch<'a> {
    pub(crate) fn load(
        rel: &'a HostRel,
        entry: &CSiftPartitionEntry,
        tv: &CSiftPartTailView,
        snap_manifest_ver: u64,
        cand_recs: &[crate::f2::storage::abi::base::CPendDelRec],
    ) -> Result<Option<Self>, SiftError> {
        use crate::abi::consts::SIFT_CDLA_INDEXED_DIR;
        use crate::manifest::col_delta::chain::{sift_col_delta_check_link, sift_col_delta_page_check};
        use crate::manifest::col_delta::{anchor_has_chain, anchor_sane};
        use sift_abi::pg::INVALID_BLOCK_NUMBER;
        use sift_f2_manifest::col_delta::SiftColDeltaPageData;
        use sift_f2_wire::page::SIFT_PAGE_DATA_OFFSET;
        use sift_pg_core::sys::common::AlignedPage;
        use sift_pg_table::cd::dir_cov_pg::CSiftColDeltaDirEntry;
        use sift_pg_table::leaf::cd_disk::{cd_anchor_stamp, sift_col_delta_safe_cddir_entries};

        unsafe {
            if !rel.is_index() || !tv.has_col_delta {
                return Ok(None);
            }
            let anc = tv.col_delta;
            let pid = entry.part_id;
            if !anchor_sane(&anc) {
                return Err(cd_corrupt(rel, c"the anchor of a chain is not one of this format", pid, true));
            }
            if !anchor_has_chain(&anc) {
                return Ok(None);
            }
            let stamp = cd_anchor_stamp(&*(&raw const anc).cast());
            let mut pages: Vec<CdPageRef> = Vec::new();
            if (anc.flags & SIFT_CDLA_INDEXED_DIR) != 0 {
                if !tv.cd_entries.is_null() {
                    let n = tv.ncd_entries.max(0) as usize;
                    pages.reserve(n);
                    let base = tv.cd_entries.cast::<CSiftColDeltaDirEntry>();
                    for i in 0..n {
                        let e = &*base.add(i);
                        pages.push(CdPageRef { blkno: e.blkno, part_gen: e.part_gen });
                    }
                } else {
                    let read = sift_col_delta_safe_cddir_entries(rel, pid, &*(&raw const tv.col_delta).cast())?;
                    if read.why.is_null() && !read.entries.is_null() {
                        let n = usize::from(anc.npages);
                        pages.reserve(n);
                        for i in 0..n {
                            let e = &*read.entries.add(i);
                            pages.push(CdPageRef { blkno: e.blkno, part_gen: e.part_gen });
                        }
                    }
                    if !read.entries.is_null() {
                        crate::manifest::sift_r3_pfree(read.entries);
                    }
                    if !read.dir_blks.is_null() {
                        crate::manifest::sift_r3_pfree(read.dir_blks);
                    }
                    if !read.why.is_null() {
                        let why = core::ffi::CStr::from_ptr(read.why);
                        return Err(cd_page_err(rel, pid, anc.delta_head_blkno, stamp, snap_manifest_ver, why));
                    }
                }
            } else {
                let n = usize::from(anc.npages);
                let mut disk = crate::host::CSiftColDeltaDiskReader {
                    rel: rel.as_ptr(),
                    part_id: pid as u32,
                    snap_manifest_ver,
                    head_mask: ptr::null_mut(),
                };
                let reader = crate::host::sift_col_delta_disk_reader(&mut disk);
                let mut page_buf = AlignedPage::zero();
                let mut blks = Vec::with_capacity(n);
                let mut blk = anc.delta_head_blkno;
                for depth in (1..=n).rev() {
                    sift_pg_base::pg::check_interrupts()?;
                    let mut why = pg_try_call(|| (reader.read)(reader.ctx, blk, page_buf.0.as_mut_ptr().cast()))?;
                    if why.is_null() {
                        why = sift_col_delta_page_check(page_buf.0.as_ptr());
                    }
                    let prev =
                        SiftColDeltaPageData::decode(&page_buf.0[SIFT_PAGE_DATA_OFFSET..]).unwrap_or_default().prev_blk;
                    if why.is_null() {
                        let expect_prev = if depth == 1 { INVALID_BLOCK_NUMBER } else { prev };
                        if let Err(reason) = sift_col_delta_check_link(&page_buf.0, depth as c_int, expect_prev) {
                            why = reason.as_ptr();
                        }
                    }
                    if !why.is_null() {
                        let why = core::ffi::CStr::from_ptr(why);
                        return Err(cd_page_err(rel, pid, anc.delta_head_blkno, stamp, snap_manifest_ver, why));
                    }
                    blks.push(blk);
                    blk = prev;
                }
                blks.reverse();
                pages = blks.into_iter().map(|blkno| CdPageRef { blkno, part_gen: 0 }).collect();
            }
            if pages.is_empty() {
                return Ok(None);
            }
            let mut batch = Self {
                rel,
                part_id: pid,
                snap_manifest_ver,
                head_blkno: anc.delta_head_blkno,
                anchor_stamp: stamp,
                pages,
                moved_parts: FxSet::default(),
                by_part: FxMap::default(),
            };
            let mut cand_tids: FxSet<u64> = FxSet::with_capacity_and_hasher(cand_recs.len(), Default::default());
            for r in cand_recs {
                cand_tids.insert(r.tid);
            }
            let mut moved_parts: FxSet<u64> = FxSet::default();
            let mut latest_slot: FxMap<(u64, u32, u16), (u64, u32)> = FxMap::default();
            let mut last_part_gen = 0u64;
            batch.stream_moves(0, |mv, seq| {
                if mv.part_gen != last_part_gen {
                    moved_parts.insert(mv.part_gen);
                    last_part_gen = mv.part_gen;
                }
                let slot = (mv.part_gen, mv.granule_id, mv.row_ordinal);
                if cand_tids.contains(&mv.new_tid) || (!latest_slot.is_empty() && latest_slot.contains_key(&slot)) {
                    latest_slot.insert(slot, (mv.new_tid, seq));
                }
            })?;
            if moved_parts.is_empty() {
                return Ok(None);
            }
            let mut by_tid: FxMap<u64, crate::f2::manifest::col_delta_idx::CSiftCdRemap> = FxMap::default();
            for ((part_gen, granule_id, row), (new_tid, seq)) in latest_slot {
                if !cand_tids.contains(&new_tid) {
                    continue;
                }
                let rec = crate::f2::manifest::col_delta_idx::CSiftCdRemap { part_gen, granule_id, row, new_tid, seq };
                match by_tid.get_mut(&new_tid) {
                    Some(prev) if prev.seq >= seq => {}
                    Some(prev) => *prev = rec,
                    None => {
                        by_tid.insert(new_tid, rec);
                    }
                }
            }
            let mut by_part: FxMap<u64, Vec<crate::f2::manifest::col_delta_idx::CSiftCdRemap>> = FxMap::default();
            for rec in by_tid.into_values() {
                by_part.entry(rec.part_gen).or_default().push(rec);
            }
            for list in by_part.values_mut() {
                list.sort_unstable_by(|a, b| a.granule_id.cmp(&b.granule_id).then_with(|| a.row.cmp(&b.row)));
            }
            batch.moved_parts = moved_parts;
            batch.by_part = by_part;
            Ok(Some(batch))
        }
    }

    pub(crate) fn part_has_remapped_hit(&self, part_gen: u64) -> bool {
        self.by_part.contains_key(&part_gen)
    }

    pub(crate) fn part_has_moves(&self, part_gen: u64) -> bool {
        self.moved_parts.contains(&part_gen)
    }

    pub(crate) fn remapped_for_part(&self, part_gen: u64) -> &[crate::f2::manifest::col_delta_idx::CSiftCdRemap] {
        self.by_part.get(&part_gen).map_or(&[], Vec::as_slice)
    }

    pub(crate) fn find_superseded(&self, part_gen: u64, hits: &[(u32, u16, u64)]) -> Result<Vec<bool>, SiftError> {
        if hits.is_empty() || !self.moved_parts.contains(&part_gen) {
            return Ok(vec![false; hits.len()]);
        }
        let mut latest: FxMap<(u32, u16), u64> = FxMap::with_capacity_and_hasher(hits.len(), Default::default());
        for &(g, r, _) in hits {
            latest.insert((g, r), 0u64);
        }
        self.stream_moves(part_gen, |mv, _| {
            if mv.part_gen == part_gen
                && let Some(slot) = latest.get_mut(&(mv.granule_id, mv.row_ordinal))
            {
                *slot = mv.new_tid;
            }
        })?;
        Ok(hits
            .iter()
            .map(|&(g, r, orig_tid)| {
                let now = latest[&(g, r)];
                now != 0 && now != orig_tid
            })
            .collect())
    }

    fn stream_moves(
        &self,
        part_filter: u64,
        mut on_move: impl FnMut(&crate::f2::manifest::col_delta_types::CSiftColDeltaMove, u32),
    ) -> Result<(), SiftError> {
        use crate::f2::manifest::col_delta_batch::{
            sift_col_delta_decode_move, sift_col_delta_recs_init_hdrs, sift_col_delta_recs_next,
        };
        use crate::f2::manifest::col_delta_types::{CSiftColDeltaMove, CSiftColDeltaRecs};
        use crate::manifest::col_delta::CSiftColDeltaPageData;
        use crate::manifest::col_delta::chain::{sift_col_delta_check_link, sift_col_delta_page_check};
        use crate::manifest::fm::sift_r3_cd_ops_visible_try;
        use crate::manifest::page_used;
        use sift_abi::pg::INVALID_BLOCK_NUMBER;
        use sift_f2_manifest::col_delta::SiftColDeltaEntryHdr;
        use sift_f2_wire::page::SIFT_PAGE_DATA_OFFSET;
        use sift_pg_core::sys::common::AlignedPage;

        unsafe {
            let ops = CCdOps::visibility(None);
            let mut disk = crate::host::CSiftColDeltaDiskReader {
                rel: self.rel.as_ptr(),
                part_id: self.part_id as u32,
                snap_manifest_ver: self.snap_manifest_ver,
                head_mask: ptr::null_mut(),
            };
            let reader = crate::host::sift_col_delta_disk_reader(&mut disk);
            let mut page_buf = AlignedPage::zero();
            let mut recs = Box::new(<CSiftColDeltaRecs as FromZeros>::new_zeroed());
            let mut seq = 0u32;
            for (i, pe) in self.pages.iter().enumerate() {
                if part_filter != 0 && pe.part_gen != 0 && pe.part_gen != part_filter {
                    continue;
                }
                sift_pg_base::pg::check_interrupts()?;
                let mut why = pg_try_call(|| (reader.read)(reader.ctx, pe.blkno, page_buf.0.as_mut_ptr().cast()))?;
                if why.is_null() {
                    why = sift_col_delta_page_check(page_buf.0.as_ptr());
                }
                if why.is_null() {
                    let prev = if i == 0 { INVALID_BLOCK_NUMBER } else { self.pages[i - 1].blkno };
                    if let Err(reason) = sift_col_delta_check_link(&page_buf.0, (i + 1) as c_int, prev) {
                        why = reason.as_ptr();
                    }
                }
                if !why.is_null() {
                    let why = core::ffi::CStr::from_ptr(why);
                    return Err(cd_page_err(
                        self.rel,
                        self.part_id,
                        self.head_blkno,
                        self.anchor_stamp,
                        self.snap_manifest_ver,
                        why,
                    ));
                }
                let buf = &page_buf.0;
                let first = buf.as_ptr().add(SIFT_PAGE_DATA_OFFSET + core::mem::size_of::<CSiftColDeltaPageData>());
                let end = buf.as_ptr().add(SIFT_PAGE_DATA_OFFSET + page_used(buf));
                sift_col_delta_recs_init_hdrs(&mut *recs, first, end);
                let recs_ref = &mut *recs;
                let (mut rec, mut h) = (ptr::null(), SiftColDeltaEntryHdr::default());
                let mut vis_cache: Option<(u32, u32, bool)> = None;
                while sift_col_delta_recs_next(recs_ref, &mut rec, &mut h) {
                    let mut mv = CSiftColDeltaMove::default();
                    if sift_col_delta_decode_move(recs_ref, rec, &h, &mut mv) {
                        let vis = match vis_cache {
                            Some((x, c, v)) if x == h.xmin && c == h.cid => v,
                            _ => {
                                let v = sift_r3_cd_ops_visible_try(&*(&raw const ops).cast(), h.xmin, h.cid)?;
                                vis_cache = Some((h.xmin, h.cid, v));
                                v
                            }
                        };
                        if vis {
                            on_move(&mv, seq);
                        }
                    }
                    seq = seq.wrapping_add(1);
                }
            }
            Ok(())
        }
    }
}
/// # Safety
/// The index, partition and part belong to one snapshot. The map
/// is allocated in the current context.
pub fn part_deltas<'a>(
    cx: McxtRef<'a>,
    rel: &HostRel,
    e: &CSiftPartitionEntry,
    tv: Option<&CSiftPartTailView>,
    snap_manifest_ver: u64,
    p: &CSiftPart,
    xc: &mut CXidCache,
    built: impl FnOnce(i32) -> Result<(), SiftError>,
) -> Result<Option<sift_pg_base::pg::PgBox<'a, CSiftColDeltaPartMap>>, SiftError> {
    (crate::host::bindings().preagg.f2c_phase_visit)(PHASE_PATCH_OPEN);
    unsafe {
        let part_gen = p.hdr().part_gen;
        let prune = CCdPrune { part_gen, ..Default::default() };
        let mut chain: CSiftColDeltaChain = FromZeros::new_zeroed();
        let captured = tv.is_none();
        if captured && (e.flags & CD_PARTENTRY_HAS_COL_DELTA) == 0
            || !sift_cd_pg_chain_load_try(rel, e, tv, Some(&prune), snap_manifest_ver, captured, part_gen, &mut chain)?
        {
            return Ok(None);
        }
        let xc = ptr::from_mut(xc).cast();
        let sees = |xmin, cid| pg_try_call(|| sift_cd_pg_vis_inserted(xc, xmin, cid));
        let (map, why) = build_map(cx, &mut chain, part_gen, p.hdr().ngranules, u32::MAX, u64::MAX, sees, built)?;
        if let Some(reason) = why {
            return Err(cd_corrupt(rel, reason, e.part_id, true));
        }
        Ok(map)
    }
}
fn scan_state_impl<'a>(
    s: &'a sift_abi::HostF2Scan,
    schema: &CSiftColSchema,
    snap: Option<&sift_abi::HostSnap>,
) -> Result<&'a mut SiftCdiScan, SiftError> {
    unsafe {
        let mut info: CCdScanInfo = FromZeros::new_zeroed();
        sift_cd_pg_scan_info(s.as_ptr(), &mut info);
        if let Some(cd) = info.cd.cast::<SiftCdiScan>().as_mut() {
            return Ok(cd);
        }
        let cx = McxtRef::from_raw(info.cx);
        let mut cd = cx.zeroed::<SiftCdiScan>()?;
        let nc = schema.ncols();
        let pruned = cx.alloc_zeroed_slice::<bool>(nc.max(1))?;
        cd.pruned_leaf = pruned.as_mut_ptr();
        for k in 0..info.npreds.max(0) as usize {
            let col = (*info.preds.add(k)).col as usize;
            if col < nc {
                pruned[col] = true;
            }
        }
        if info.has_bound && info.bound_leaf >= 0 && (info.bound_leaf as usize) < nc {
            pruned[info.bound_leaf as usize] = true;
        }
        (crate::host::bindings().agg.sift_f2_zones_leaves)(s, &mut pruned[..nc]);
        sift_cd_pg_xid_cache_init(&mut cd.xc, snap);
        cd.own.cx = info.cx;
        sift_cd_pg_scan_set_cd(s.as_ptr(), ptr::from_mut(&mut *cd).cast());
        Ok(cd.leak())
    }
}
fn slot_drop(sl: &mut CSiftCdiMapSlot) -> Result<(), SiftError> {
    unsafe {
        if !sl.map.is_null() {
            sift_pg_base::host_result!(sift_rs_col_delta_part_map_free(sl.map))?;
            sl.map = ptr::null_mut();
        }
        sl.built = false;
        Ok(())
    }
}
fn point_row_impl(rel: &HostRel, pin: &CSiftF2PartPin, g: u32, leaf: c_int, value: i64) -> Result<c_int, SiftError> {
    unsafe {
        super::pg_op::cd_phase(90);
        let n = pin.granules()[g as usize].nrows as usize;
        let cur = sift_pg_base::pg::externs::CurrentMemoryContext;
        let mut tmp = ptr::null_mut();
        sift_pg_base::host_result!(sift_r3_host_alloc_exact_cx(cur, c"sift delta key".as_ptr(), &mut tmp))?;
        let mut vals = vec![0i64; n];
        let mut nulls = vec![false; n];
        let read_res = {
            let _g = sift_pg_base::pg::PgMcxtGuard::switch(tmp);
            sift_cd_pg_point_row_read_try(rel, pin, g, leaf, &mut vals, &mut nulls)
        };
        pg_mcxt_delete(tmp);
        read_res?;
        Ok(find_unique_point_row(&vals, &nulls, value))
    }
}
#[inline]
fn is_integer_leaf(d: &CColDef) -> bool {
    d.store == SIFT_COLS_INT && d.lane == 0 && d.parent < 0
}
pub(crate) fn sift_cdi_point_pred<'a>(rel: &HostRel, s: &'a sift_abi::HostF2Scan) -> Option<&'a CColPred> {
    unsafe {
        super::pg_op::cd_phase(91);
        let mut f_ptr = ptr::null();
        let mut schema = ptr::null();
        sift_cd_pg_col_info(rel.as_ptr(), ptr::null(), 0, ptr::null_mut(), &mut schema, &mut f_ptr, ptr::null_mut());
        let (f, sch) = (&*f_ptr, &*schema);
        let leaf = f.key_cols().first().map_or(-1, |&c| i32::from(c));
        let mut info: CCdScanInfo = FromZeros::new_zeroed();
        sift_cd_pg_scan_info(s.as_ptr(), &mut info);
        if leaf < 0 || info.has_union_keys {
            return None;
        }
        let col_def = &sch.cols()[leaf as usize];
        if !is_integer_leaf(col_def) {
            return None;
        }
        for p in sift_pg_base::guard::opt_slice(info.preds, info.npreds.max(0) as usize) {
            if p.col == leaf && p.op == COL_CMP_EQ_I32 && p.nvals == 1 && !p.vals.is_null() {
                let v0 = &*p.vals;
                let overflow = v0._rest[9] != 0;
                if !v0.is_null()
                    && !overflow
                    && !(crate::host::bindings().agg.sift_f2_undecided)(
                        core::ptr::from_ref(col_def).cast(),
                        core::ptr::from_ref(p).cast(),
                    )
                {
                    return Some(p);
                }
            }
        }
        None
    }
}

fn point_map_impl<'a>(
    s: &'a sift_abi::HostF2Scan,
    slot: Option<&mut CSiftCdiMapSlot>,
    rel: &HostRel,
    schema: &CSiftColSchema,
    e: &CSiftPartitionEntry,
    tv: &CSiftPartTailView,
    ver: u64,
    pin: &CSiftF2PartPin,
    snap: Option<&sift_abi::HostSnap>,
    g: u32,
) -> Result<Option<Option<&'a CSiftColDeltaPartMap>>, SiftError> {
    unsafe {
        let Some(p) = sift_cdi_point_pred(rel, s) else {
            return Ok(None);
        };
        let (col, val_i) = (p.col, (*p.vals).i64_val());
        let row = point_row_impl(rel, pin, g, col, val_i)?;
        if row < 0 {
            return Ok(None);
        }
        let cd = scan_state_impl(s, schema, snap)?;
        let dst = slot.unwrap_or_else(|| &mut cd.own);
        slot_drop(dst)?;
        let _g = sift_pg_base::pg::PgMcxtGuard::switch(dst.cx);
        let cx = McxtRef::from_raw(dst.cx);
        let mut collector = sift_rs_col_delta_collector_new(cx)?;
        let (part_gen, ngranules) = (pin.part_gen, pin.granules().len() as u32);
        let mut target = CSiftColDeltaTarget { part_gen, granule_id: g, row_ordinal: row as u16, tid: 0 };
        let ops = CCdOps::visibility(Some(&mut cd.xc));
        if let Err(e) =
            sift_cd_pg_col_delta_point_try(rel, e.part_id, tv, ver, &mut target, &ops, Some(&mut *collector))
        {
            sift_col_delta_collector_free(collector);
            return Err(e);
        }
        let map = sift_rs_col_delta_part_map_take(cx, &mut collector, part_gen, ngranules);
        sift_col_delta_collector_free(collector);
        let map = map?.map_or(ptr::null_mut(), |m| m.into_raw());
        dst.map = map;
        Ok(Some(map.as_ref()))
    }
}

pub(crate) fn scan_begin_part_impl<'a>(
    s: &'a sift_abi::HostF2Scan,
    slot: Option<&mut CSiftCdiMapSlot>,
    rel: &HostRel,
    schema: &CSiftColSchema,
    e: &CSiftPartitionEntry,
    tv: Option<&CSiftPartTailView>,
    ver: u64,
    part: &CSiftPart,
    snap: Option<&sift_abi::HostSnap>,
) -> Result<Option<&'a CSiftColDeltaPartMap>, SiftError> {
    unsafe {
        let has_cd = if let Some(tv) = tv { tv.has_col_delta } else { (e.flags & CD_PARTENTRY_HAS_COL_DELTA) != 0 };
        if !has_cd {
            if let Some(slot) = slot {
                slot_drop(slot)?;
            } else {
                let mut info: CCdScanInfo = FromZeros::new_zeroed();
                sift_cd_pg_scan_info(s.as_ptr(), &mut info);
                if !info.cd.is_null() {
                    slot_drop(&mut (*info.cd.cast::<SiftCdiScan>()).own)?;
                }
            }
            return Ok(None);
        }
        let cd = scan_state_impl(s, schema, snap)?;
        let dst = slot.unwrap_or_else(|| &mut cd.own);
        let (sl, pid, pgen) = (dst, e.part_id, part.hdr().part_gen);
        if sl.built && sl.part_id == pid && sl.part_gen == pgen {
            return Ok(sl.map.as_ref());
        }
        slot_drop(sl)?;
        sl.part_id = pid;
        sl.part_gen = pgen;
        let _g = sift_pg_base::pg::PgMcxtGuard::switch(sl.cx);
        sl.map = part_deltas(McxtRef::from_raw(sl.cx), rel, e, tv, ver, part, &mut cd.xc, |_| Ok(()))?
            .map_or(ptr::null_mut(), |m| m.into_raw());
        sl.built = true;
        Ok(sl.map.as_ref())
    }
}

pub(crate) fn sift_cdi_scan_begin_part<'a>(
    s: &'a sift_abi::HostF2Scan,
    slot: Option<&mut CSiftCdiMapSlot>,
    rel: &HostRel,
    schema: &CSiftColSchema,
    e: &CSiftPartitionEntry,
    tv: Option<&CSiftPartTailView>,
    snap_manifest_ver: u64,
    part: &CSiftPart,
    snap: Option<&sift_abi::HostSnap>,
) -> Option<&'a CSiftColDeltaPartMap> {
    run_pg_out(Some(rel), None, || scan_begin_part_impl(s, slot, rel, schema, e, tv, snap_manifest_ver, part, snap))
}
pub(crate) fn sift_cdi_map_exceptions<'a>(
    s: &sift_abi::HostF2Scan,
    map: Option<&CSiftColDeltaPartMap>,
    schema: &CSiftColSchema,
    exc: &'a [CVariantExcSummary],
) -> Result<&'a [CVariantExcSummary], SiftError> {
    unsafe {
        let Some(map) = map else { return Ok(exc) };
        let mut info: CCdScanInfo = FromZeros::new_zeroed();
        sift_cd_pg_scan_info(s.as_ptr(), &mut info);
        let Some(cd) = info.cd.cast::<SiftCdiScan>().as_ref() else { return Ok(exc) };
        let pruned = sift_pg_base::guard::opt_slice(cd.pruned_leaf, schema.ncols());
        sift_rs_cdi_exceptions(Some(map), exc, pruned, McxtRef::from_raw(info.cx))
    }
}
pub(crate) fn sift_cdi_pin_exceptions<'a>(
    s: &'a sift_abi::HostF2Scan,
    mut slot: Option<&mut CSiftCdiMapSlot>,
    rel: &HostRel,
    schema: &CSiftColSchema,
    e: &CSiftPartitionEntry,
    tv: Option<&CSiftPartTailView>,
    ver: u64,
    pin: &mut CSiftF2PartPin,
    snap: Option<&sift_abi::HostSnap>,
    only_g: u32,
) -> Result<(&'a [CVariantExcSummary], Option<&'a CSiftColDeltaPartMap>), SiftError> {
    unsafe {
        let mut nexc = 0;
        let exc = sift_f2_pin_exc(rel.as_ptr(), ptr::from_mut(pin).cast(), &mut nexc);
        let point = match tv {
            Some(tail) if tail.has_col_delta && only_g != u32::MAX && nexc == 0 => {
                point_map_impl(s, slot.as_deref_mut(), rel, schema, e, tail, ver, pin, snap, only_g)?
            }
            _ => None,
        };
        let map = match point {
            Some(map) => map,
            None => scan_begin_part_impl(s, slot, rel, schema, e, tv, ver, &*pin.part_ptr(), snap)?,
        };
        let entries = sift_pg_base::guard::opt_slice(exc, nexc.max(0) as usize);
        Ok((sift_cdi_map_exceptions(s, map, schema, entries)?, map))
    }
}
#[inline]
pub unsafe extern "C" fn sift_cdi_map_granule(map: *const CSiftColDeltaPartMap, g: u32) -> *const CSiftColDeltaGranMap {
    unsafe { map.as_ref().and_then(|m| PartDeltas::new(m).granule(g)).map_or(ptr::null(), |g| g.0) }
}
pub fn sift_cdi_map_remaps(map: Option<&CSiftColDeltaPartMap>, g: u32) -> bool {
    map.and_then(|m| PartDeltas::new(m).granule(g)).is_some_and(GranuleDeltas::moves_rows)
}
pub fn sift_cdi_map_patch(
    map: Option<&CSiftColDeltaPartMap>,
    schema: &CSiftColSchema,
    g: u32,
    views: &mut [CColView],
    n: c_int,
    cx: &sift_abi::HostMemCtx,
) -> bool {
    run_pg_out(None, false, || {
        let Some(granule) = map.and_then(|m| PartDeltas::new(m).granule(g)) else { return Ok(false) };
        let parent = sift_rs_cdi_schema_parent(schema, cx)?;
        let views = &mut views[..schema.ncols()];
        sift_rs_cdi_patch_granule_att(granule.0, Some(parent), None, views, None, n, cx)?;
        Ok(granule.moves_rows())
    })
}
pub unsafe extern "C" fn sift_cdi_map_remap_tids(map: Option<&CSiftColDeltaPartMap>, g: u32, tids: *mut u64, n: c_int) {
    let Some(map) = map else { return };
    run_pg(None, || unsafe {
        let gm = sift_cdi_map_granule(map, g);
        if let Some(gm) = gm.as_ref().filter(|_| !tids.is_null()) {
            sift_rs_cdi_remap_tids(gm, sift_pg_base::guard::opt_slice_mut(tids, n as usize))?;
        }
        Ok(())
    });
}
pub unsafe extern "C" fn sift_cdi_read_tids(
    rel: *mut HostRel,
    part: *const CSiftPart,
    dir: *const CGranuleDesc,
    g: u32,
    gm: *const CSiftColDeltaGranMap,
) -> *mut u64 {
    run_pg_out(unsafe { rel.as_ref() }, ptr::null_mut(), || unsafe {
        let reader = sift_pg_col::host::types::GranuleReader::borrow(&*rel, part.cast(), dir.cast())?;
        let mut tids = crate::f2::storage::granule::part::read_tids::sift_r3_part_read_tids(reader, g)?;
        if let Some(map) = gm.as_ref().filter(|map| GranuleDeltas(map).moves_rows()) {
            sift_rs_cdi_remap_tids(map, &mut tids)?;
        }
        Ok(tids.into_raw().cast())
    })
}
