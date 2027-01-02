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
    let result = unsafe { sift_rs_cd_remap_build(cx, &chain, visible) };
    unsafe { sift_col_delta_chain_free(&mut chain) };
    result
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
        unsafe { pg_try_call(|| committed_or_current_cb(ptr::null_mut(), xmin, cid)) }
    })
}
pub unsafe extern "C" fn sift_cdi_remap_load(
    rel: *mut HostRel,
    entry: *const CSiftPartitionEntry,
    tv: *const CSiftPartTailView,
    snap_manifest_ver: u64,
) -> *mut CSiftCdRemapMap {
    unsafe {
        let open = sift_pg_base::pg::held(rel);

        run_pg_out(Some(open), ptr::null_mut(), || {
            cdi_remap_load_inner(
                McxtRef::from_raw(sift_pg_base::pg::xact::current_context()),
                open,
                &*entry,
                tv.as_ref(),
                snap_manifest_ver,
            )
            .map(|map| map.map_or(ptr::null_mut(), |m| m.leak()))
        })
    }
}
/// # Safety
/// The index, partition and part belong to one snapshot. The map
/// is allocated in the current context.
pub unsafe fn part_deltas<'a>(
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
unsafe fn scan_state_impl<'a>(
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
unsafe fn slot_drop(sl: &mut CSiftCdiMapSlot) -> Result<(), SiftError> {
    unsafe {
        if !sl.map.is_null() {
            sift_pg_base::host_result!(sift_rs_col_delta_part_map_free(sl.map))?;
            sl.map = ptr::null_mut();
        }
        sl.built = false;
        Ok(())
    }
}
unsafe fn point_row_impl(
    rel: &HostRel,
    pin: &CSiftF2PartPin,
    g: u32,
    leaf: c_int,
    value: i64,
) -> Result<c_int, SiftError> {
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
pub(crate) unsafe fn sift_cdi_point_pred<'a>(rel: &HostRel, s: &'a sift_abi::HostF2Scan) -> Option<&'a CColPred> {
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

unsafe fn point_map_impl<'a>(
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

pub(crate) unsafe fn scan_begin_part_impl<'a>(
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

pub(crate) unsafe fn sift_cdi_scan_begin_part<'a>(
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
    run_pg_out(Some(rel), None, || unsafe {
        scan_begin_part_impl(s, slot, rel, schema, e, tv, snap_manifest_ver, part, snap)
    })
}
pub(crate) unsafe fn sift_cdi_map_exceptions<'a>(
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
pub(crate) unsafe fn sift_cdi_pin_exceptions<'a>(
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
pub unsafe fn sift_cdi_map_remaps(map: Option<&CSiftColDeltaPartMap>, g: u32) -> bool {
    unsafe { map.and_then(|m| PartDeltas::new(m).granule(g)).is_some_and(GranuleDeltas::moves_rows) }
}
pub unsafe fn sift_cdi_map_patch(
    map: Option<&CSiftColDeltaPartMap>,
    schema: &CSiftColSchema,
    g: u32,
    views: &mut [CColView],
    n: c_int,
    cx: &sift_abi::HostMemCtx,
) -> bool {
    run_pg_out(None, false, || unsafe {
        let Some(granule) = map.and_then(|m| PartDeltas::new(m).granule(g)) else { return Ok(false) };
        let parent = sift_rs_cdi_schema_parent(schema, cx)?;
        let views = &mut views[..schema.ncols()];
        sift_rs_cdi_patch_granule_att(granule.0, Some(parent), None, views, None, n, cx)?;
        Ok(granule.moves_rows())
    })
}
pub unsafe extern "C" fn sift_cdi_map_remap_tids(map: *const CSiftColDeltaPartMap, g: u32, tids: *mut u64, n: c_int) {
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
