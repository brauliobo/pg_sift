pub(super) use super::types::{
    CPartPreds, CScanOp, CScanPgInfo, CSiftF2Spans, FLG_TIDS_UNNEEDED, sift_scan_pg_misc_cb_c, sift_scan_pg_set,
};
use crate::f2::consts::SIFT_IOS_SELECTIVE;
pub(super) use crate::f2::consts::{PG_INVALID_BLOCK, SIFT_DICT_KIND_STR};
use crate::f2::manifest::rt::io_meta::f2_pages;
pub(super) use crate::f2::storage::abi::base::{CColPred, CGranuleDesc, CSecDirEntry, CVariantExcSummary};
pub(super) use crate::f2::storage::abi::consts::SIFT_DICT_KIND_FSST;
use crate::f2::storage::abi::consts::{SIFT_L0_SLAB_MAGIC, SIFT_TSTRIDE_ROWS};
pub(super) use crate::f2::storage::abi::structs::{CSiftColSchema, CSiftF2Rel, CSiftPartDesc};
pub(super) use crate::f2::storage::compact::runner::pg_try::{part_l0_head, pg_try};
use crate::f2::storage::l0::zone_verdict::SiftZone;
use crate::f2::storage::store::op_dispatch::{pdel_has, pred_nleaves};
pub(super) use crate::f2::storage::store::types::{CSiftGranuleView, pg_free, scan_mask_empty, scan_mask_intersect};
pub(super) use crate::f2::storage::store::types_scan::{CSiftDictPredCache, CSiftPartDict};
use core::ffi::{c_int, c_void};
use core::ptr::{self, from_ref};
pub use sift_abi::ffi::CItemPointerData as CItemPointer;
use sift_abi::pg::INVALID_BUFFER;
use sift_abi::{HostF2Scan, HostIndexScan, HostPendingIndex, HostRel};
use sift_f2_l0::l0_wire::L0SlabPageHeader;
use sift_host::SiftError;
use sift_page::{PageAt, PageSource, PinnedPage};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::McxtRef;
use sift_pg_col::host::types::{CSiftPart, CSiftPartReadPage};
use sift_pg_sys::pg::UnlockReleaseBuffer;
pub(super) const SIFT_PT_L0_SLAB_U32: u32 = 37;
pub(super) const SIFT_PT_DATA_U32: u32 = 4;
#[inline]
pub(super) fn opt_ptr<T, U>(v: Option<&T>) -> *const U {
    v.map_or(ptr::null(), |x| from_ref(x).cast())
}
#[inline]
pub(super) fn slice_ptr<T, U>(s: &[T]) -> *const U {
    if s.is_empty() { ptr::null() } else { s.as_ptr().cast() }
}
unsafe extern "C" {
    pub(super) fn sift_cfstr_memo_open(cx: *mut sift_abi::HostMemCtx) -> bool;
    pub(super) fn sift_f2_sink_verdict(
        s: *const HostF2Scan,
        v: c_int,
        live: *mut u64,
        maybe: *mut u64,
        r: c_int,
        err: *mut sift_abi::SiftErrBuf,
    ) -> sift_abi::SiftStatus;
}
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static mut sift_f2_scan_stats: [i64; 15] = [0; 15];
pub(super) unsafe fn sift_f2_deferred_leaf_zone(
    ctx: *mut c_void,
    leaf: c_int,
    zone_out: *mut crate::f2::storage::l0::zone_verdict::SiftZone,
    nrows_out: *mut u32,
) -> bool {
    unsafe {
        sift_pg_base::pg::frame::global::result_out(false, |out| {
            if let Some((zone, rows)) = (crate::host::bindings().agg.sift_f2_deferred_leaf_zone)(&*ctx.cast(), leaf)? {
                zone_out.write(zone);
                nrows_out.write(rows);
                *out = true;
            }
            Ok(())
        })
    }
}
pub(crate) use crate::host::sift_dict_pred_prepare;
#[inline]
pub fn sift_part_dict_load(rel: &HostRel, part: &CSiftPart, col: c_int, kind: c_int) -> *const CSiftPartDict {
    (unsafe { crate::host::sift_part_dict_load(rel.as_ptr().cast(), part, col, kind) }).cast()
}
pub(super) use crate::f2::storage::root::stor::gbuf::sift_f2_pin_hold;
pub(super) struct PinGuard(*mut crate::f2::storage::abi::structs::CSiftF2PartPin);
impl PinGuard {
    pub(super) fn hold(rel: &HostRel, desc: &CSiftPartDesc, part_id: u32) -> Result<Self, SiftError> {
        unsafe {
            let p = pg_try(move || {
                let pin = crate::f2::storage::root::trampolines::sift_f2_scan_pin(
                    rel.as_ptr(),
                    from_ref(desc).cast(),
                    part_id,
                );
                sift_f2_pin_hold(&*pin.cast()).cast()
            })?;
            Ok(Self(p))
        }
    }
}
impl core::ops::Deref for PinGuard {
    type Target = crate::f2::storage::abi::structs::CSiftF2PartPin;
    fn deref(&self) -> &Self::Target {
        unsafe { &*self.0 }
    }
}
impl core::ops::DerefMut for PinGuard {
    fn deref_mut(&mut self) -> &mut Self::Target {
        unsafe { &mut *self.0 }
    }
}
impl Drop for PinGuard {
    fn drop(&mut self) {
        unsafe { crate::f2::storage::root::stor::gbuf::sift_f2_pin_unhold(self.0.cast()) };
    }
}
#[inline]
pub(super) unsafe fn sift_f2_deferred_load_elems(ctx: *mut c_void, leaf: c_int, elems: *const u16, nelems: c_int) {
    unsafe {
        let load = &*ctx.cast::<super::sparse_gran::F2DeferredLoadCtx>();
        if !load.has_cdi || (*load.pp).cd_map.is_null() {
            sift_pg_base::pg::frame::global::result(|| {
                (crate::host::bindings().agg.sift_f2_deferred_load_elems)(
                    &mut *ctx.cast(),
                    leaf,
                    crate::guard::opt_slice(elems, nelems.max(0) as usize),
                )
            });
        } else if opt_slice(load.views, leaf as usize + 1)[leaf as usize].isnull.is_null() {
            super::sparse_run::sift_rs_scan_deferred_load_leaves(ctx, &leaf, 1, ptr::null(), load.n);
        }
    }
}
pub(crate) fn scan_pg_gran_stat(s: &HostF2Scan, field: c_int, add: u64) {
    unsafe {
        if field == 11 || field == 12 {
            let mut a = CScanOp { s: s.as_ptr(), u0: add, ..Default::default() };
            sift_scan_pg_misc_cb_c(if field == 11 { 14 } else { 15 }, &mut a);
            return;
        }
        let info = CScanPgInfo::load(s);
        let Some(g) = info.grans.cast::<sift_pg_table::types::CSiftF2GranCounts>().as_mut() else {
            return;
        };
        let slot = match field {
            0 => &mut g.scanned,
            1 => &mut g.pruned_zone,
            2 => &mut g.pruned_bloom,
            3 => &mut g.pruned_skip,
            4 => &mut g.pruned_dict,
            5 => &mut g.pruned_search,
            6 => &mut g.pruned_tid,
            7 => &mut g.pruned_router,
            8 => &mut g.l0_slabs_read,
            9 => &mut g.bytes_compressed,
            10 => &mut g.bytes_decoded,
            13 => &mut g.point_rows,
            14 => &mut g.aio_batches,
            15 => &mut g.aio_blocks,
            _ => return,
        };
        *slot = slot.wrapping_add(add);
    }
}
#[inline]
pub(crate) fn scan_pg_stat(field: c_int, add: u64) {
    #[cfg(feature = "testing")]
    {
        // SAFETY: only this backend counts, and `field` is a `STAT_` number of the struct of counters.
        unsafe { sift_f2_scan_stats[field as usize] += add as i64 };
    }
    #[cfg(not(feature = "testing"))]
    let _ = (field, add);
}
pub(super) unsafe extern "C" fn scan_part_match_cb(
    e: *const sift_f2_manifest::wire::SiftPartitionEntry,
    arg: *mut HostF2Scan,
) -> bool {
    unsafe {
        let info = CScanPgInfo::load(&*arg);
        crate::storage::part::prune::entry_meets_keys(
            e.cast::<crate::storage::abi::structs::CSiftPartitionEntry>().as_ref(),
            info.keys_ptr.cast::<crate::storage::part::prune::CF2KeySet>().as_ref(),
        )
    }
}
#[inline]
pub(crate) fn scan_pdel_has(px: &HostPendingIndex, tid: u64) -> bool {
    unsafe { pdel_has(px.as_ptr().cast::<crate::storage::store::op_dispatch::CSiftPendDelIndex>().as_ref(), tid) }
}
pub(super) struct CollectGuard<'a> {
    s: &'a HostF2Scan,
    has_grans: bool,
    prev_cache: *mut c_void,
}
impl<'a> CollectGuard<'a> {
    pub(super) fn enter(s: &'a HostF2Scan, has_grans: bool) -> Self {
        let mut a = CScanOp { s: s.as_ptr(), ..Default::default() };
        unsafe { sift_scan_pg_misc_cb_c(2, &mut a) };
        Self { s, has_grans, prev_cache: a.p0 }
    }
}
impl Drop for CollectGuard<'_> {
    fn drop(&mut self) {
        if self.has_grans {
            let mut a = CScanOp { p0: self.prev_cache, ..Default::default() };
            unsafe { sift_scan_pg_misc_cb_c(0, &mut a) };
        }
        super::types::scan_pg_set(self.s, 4, 0);
    }
}
#[inline]
pub(super) fn scan_meta_load(s: &HostF2Scan, scan: &HostIndexScan) -> CScanOp {
    let mut a = CScanOp { s: s.as_ptr(), p0: scan.as_ptr().cast(), ..Default::default() };
    unsafe { sift_scan_pg_misc_cb_c(4, &mut a) };
    a
}
#[inline]
pub(super) fn scan_needs_tix(s: &HostF2Scan, px: Option<&HostPendingIndex>) -> bool {
    let mut a = CScanOp {
        s: s.as_ptr(),
        px: px.map_or(ptr::null_mut(), HostPendingIndex::as_ptr).cast_const(),
        ..Default::default()
    };
    unsafe { sift_scan_pg_misc_cb_c(6, &mut a) };
    a.b0
}
#[inline]
pub(super) fn scan_daymask_col(pp: &CPartPreds) -> c_int {
    let mut a = CScanOp { pp: from_ref(pp).cast_mut(), ..Default::default() };
    unsafe { sift_scan_pg_misc_cb_c(13, &mut a) };
    a.k
}
pub(super) struct ScopedSpans(CSiftF2Spans);
impl ScopedSpans {
    pub(super) fn new() -> Self {
        Self(sift_pg_base::zero::FromZeros::new_zeroed())
    }
    pub(super) fn raw(&self) -> &CSiftF2Spans {
        &self.0
    }
    pub(super) fn raw_mut(&mut self) -> &mut CSiftF2Spans {
        &mut self.0
    }
    pub(super) fn items(&self, n: c_int) -> &[[u32; 2]] {
        unsafe { opt_slice(self.0.items, n.max(0) as usize) }
    }
}
impl Drop for ScopedSpans {
    fn drop(&mut self) {
        if self.0.items != (&raw const self.0.local).cast_mut().cast() {
            unsafe { pg_free(self.0.items) };
        }
    }
}
#[inline]
pub(super) fn scan_col_flags(schema: &CSiftColSchema, col: c_int, pred: Option<&CColPred>) -> (c_int, bool, bool) {
    let sv = crate::f2::storage::abi::ColSchemaRef::from_ref(schema);
    let Some(d) = usize::try_from(col).ok().and_then(|c| sv.col(c)) else {
        return (0, false, false);
    };
    let nleaves = pred.map_or(0, |p| pred_nleaves(sv.cols(), p));
    (nleaves, d.lanes > 1, !d.path.is_null() && unsafe { *d.path != 0 })
}
#[inline]
pub(super) fn scan_init_read_page(part: &mut CSiftPart) {
    let rp = sift_pg_base::pg::error::callback_result(sift_pg_base::pg::mem::alloc_typed_in::<CSiftPartReadPage>(
        ptr::null_mut(),
        1,
        true,
    ));
    part.read_page = rp.cast();
    part.read_page_mask = 0;
}
#[inline]
pub(super) fn scan_dict_cache_info(dc: Option<&CSiftDictPredCache>) -> (bool, u32, u32, u32) {
    match dc {
        Some(dc) => (true, dc.n_matches, dc.n_maybe, unsafe { from_ref(dc).cast::<u32>().read_unaligned() }),
        None => (false, 0, 0, 0),
    }
}
#[inline]
pub(super) const fn item_ptr_to_u64(tid: &CItemPointer) -> u64 {
    ((((tid.bi_hi as u64) << 16) | (tid.bi_lo as u64)) << 16) | (tid.ip_posid as u64)
}
pub(super) fn scan_read_tstride(
    rel: &HostRel,
    part: &CSiftPart,
    g: u32,
    nrows: c_int,
) -> Result<(*mut crate::f2::storage::build::proj_scan::CTimeStride, c_int), SiftError> {
    let mut n: c_int = 0;
    let np = &raw mut n;
    let strides = unsafe {
        pg_try(move || crate::host::sift_part_read_tstride(rel.as_ptr().cast(), from_ref(part).cast(), g, np))?
    };
    if n != (nrows + SIFT_TSTRIDE_ROWS - 1) / SIFT_TSTRIDE_ROWS {
        crate::f2::storage::tier::policy::pg_ereport(
            crate::f2::storage::tier::policy::PG_ERROR,
            crate::f2::storage::tier::policy::ERRCODE_DATA_CORRUPTED,
            &format!("The time stride count does not match granule {}.", g),
            None,
        )?;
    }
    Ok((strides.cast(), n))
}
pub(super) fn scan_read_l0_slab_page(
    rel: &HostRel,
    part_id: u32,
    blk: u32,
    out_buf: &mut [u8],
) -> Result<(bool, u32, u64, c_int), SiftError> {
    let dst = out_buf.as_mut_ptr();
    unsafe {
        let pin = f2_pages(rel).pin(PageAt::main(blk))?;
        let page = pin.read()?;
        let pgp = page.as_ptr();
        crate::f2::manifest::rt::io_meta::page_expect_snap_inner(
            rel,
            &page,
            blk,
            SIFT_PT_L0_SLAB_U32 as u16,
            0,
            part_id,
            0,
        )?;
        pg_try(move || {
            let data = crate::f2::storage::part::base::format_abi::sift_r3_pf_page_data(&*pgp.cast());
            let sl = data.as_ptr().cast::<L0SlabPageHeader>();
            let bad = (*sl).magic != SIFT_L0_SLAB_MAGIC || !sift_f2_l0::l0_wire::l0_slab_sum_ok(&*pgp.cast(), false);
            if bad {
                (true, (*sl).link_blk, 0, 0)
            } else {
                let used = crate::f2::storage::part::base::format_abi::sift_r3_pf_page_get_used(&*pgp.cast());
                sift_pg_base::guard::copy_opt(data.as_ptr(), dst, used as usize);
                (false, (*sl).link_blk, u64::from(used), c_int::from((*sl).nbatches))
            }
        })
    }
}
pub(super) fn scan_prefetch_pages(rel: &HostRel, part: &CSiftPart, pages: &[u64]) -> Result<(), SiftError> {
    if pages.is_empty() {
        return Ok(());
    }
    let mut stack_reqs = [crate::f2::manifest::rt::io_meta::CSiftBlockReq::default(); 64];
    let mut heap_reqs = Vec::new();
    let reqs: &mut [crate::f2::manifest::rt::io_meta::CSiftBlockReq] = if pages.len() <= stack_reqs.len() {
        &mut stack_reqs[..pages.len()]
    } else {
        heap_reqs.resize(pages.len(), crate::f2::manifest::rt::io_meta::CSiftBlockReq::default());
        &mut heap_reqs
    };
    unsafe {
        for (slot, &p) in reqs.iter_mut().zip(pages) {
            slot.blkno = crate::f2::storage::part::base::api::sift_part_page_block(part, p);
            slot.logical_page = p as u32;
        }
    }
    let mut ios: crate::f2::manifest::rt::io_meta::CSiftExtentReadStream = sift_pg_base::zero::FromZeros::new_zeroed();
    let pv = crate::f2::storage::abi::PartViewRef::from(sift_pg_col::host::types::OpenPart::from_non_null(
        core::ptr::NonNull::from(part),
    ));
    let (pgen, pid) = (pv.part_gen(), pv.part_id());
    crate::f2::manifest::rt::io_meta::ios_begin_reqs(
        &mut ios,
        rel,
        reqs,
        SIFT_PT_DATA_U32,
        pgen,
        pid,
        SIFT_IOS_SELECTIVE as u32,
    )?;
    let ios_p = &raw mut ios;
    let mut res = Ok(());
    unsafe {
        loop {
            let mut meta: crate::f2::manifest::rt::io_meta::CSiftIoBufMeta =
                sift_pg_base::zero::FromZeros::new_zeroed();
            let mp = &raw mut meta;
            match pg_try(move || crate::f2::manifest::rt::io_meta::sift_ios_next(ios_p, mp)) {
                Ok(buf) if buf != INVALID_BUFFER => {
                    if let Err(e) = pg_try(move || UnlockReleaseBuffer(buf)) {
                        res = Err(e);
                        break;
                    }
                }
                Ok(_) => break,
                Err(e) => {
                    res = Err(e);
                    break;
                }
            }
        }
        res.and(pg_try(move || crate::f2::manifest::rt::io_meta::sift_ios_end(ios_p)))
    }
}
#[allow(clippy::too_many_arguments)]
pub(super) fn scan_sparse_preload_zones(
    rel: &HostRel,
    part: &CSiftPart,
    zs: Option<&CSecDirEntry>,
    schema: &CSiftColSchema,
    s: &HostF2Scan,
    gids: &[u32],
    pred_z: &mut [SiftZone],
    has_pred_z: &mut [bool],
) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let info = CScanPgInfo::load(s);
            (crate::host::bindings().agg.sift_f2_sparse_preload_zones)(
                rel,
                part,
                zs,
                &*from_ref(schema).cast(),
                opt_slice(info.preds.cast(), info.npreds.max(0) as usize),
                gids,
                pred_z,
                has_pred_z,
            )
        })?
    }
}
pub(super) fn scan_prune_preload_zones(
    rel: &HostRel,
    s: &HostF2Scan,
    part: &CSiftPart,
    zs: Option<&CSecDirEntry>,
) -> Result<Option<Vec<Option<ptr::NonNull<SiftZone>>>>, SiftError> {
    unsafe {
        let info = CScanPgInfo::load(s);
        let zones = opt_slice(info.zones.cast(), info.nzones.max(0) as usize);
        sift_pg_base::pg::pg_try_call(|| {
            (crate::host::bindings().agg.sift_f2_prune_preload_zones)(rel, zones, part, zs)
        })?
    }
}
#[allow(clippy::too_many_arguments)]
pub(super) fn scan_zones_exclude_part(
    rel: &HostRel,
    s: &HostF2Scan,
    schema: &CSiftColSchema,
    part: &CSiftPart,
    zs: Option<&CSecDirEntry>,
    zone_by_leaf: Option<&[Option<ptr::NonNull<SiftZone>>]>,
    g: u32,
    nrows: u32,
    exc: &[CVariantExcSummary],
) -> Result<bool, SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            (crate::host::bindings().agg.sift_f2_zones_exclude_part)(
                rel,
                s,
                &*from_ref(schema).cast(),
                part,
                zs,
                zone_by_leaf.unwrap_or_default(),
                g,
                nrows,
                exc,
            )
        })?
    }
}
pub(super) fn scan_read_part_dv(
    rel: &HostRel,
    part: &CSiftPart,
    desc: &CSiftPartDesc,
    part_id: u32,
) -> Result<*mut crate::f2::storage::l0::delvec::CDv, SiftError> {
    unsafe {
        pg_try(move || {
            let all_dir = crate::host::sift_part_granule_dir(rel.as_ptr().cast(), part).cast::<CGranuleDesc>();
            let ng = Some(sift_pg_col::host::types::OpenPart::from_non_null(core::ptr::NonNull::from(part)))
                .map(crate::f2::storage::abi::PartViewRef::from)
                .map_or(0, |pv| pv.ngranules() as usize);
            let rows: Vec<u16> = opt_slice(all_dir, ng).iter().map(|g| g.nrows).collect();
            let dv = crate::f2::storage::l0::delvec::api::sift_dv_read(rel, &*from_ref(desc).cast(), part_id, &rows)
                .into_raw();
            crate::c::sift_host_free(all_dir);
            dv
        })
    }
}
pub(super) fn scan_call_gran_sink(s: &HostF2Scan, offer: &crate::host::CSiftF2GranOffer) -> Result<bool, SiftError> {
    unsafe {
        pg_try(move || {
            let info = CScanPgInfo::load(s);
            let _mcxt = (!info.caller_cx.is_null()).then(|| sift_pg_base::pg::PgMcxtGuard::switch(info.caller_cx));
            let f: unsafe extern "C" fn(*mut c_void, *const crate::host::CSiftF2GranOffer) -> bool =
                *(&raw const info.gran_sink).cast();
            f(info.gran_arg, offer)
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub(super) fn scan_cdi_patch_granule(
    schema: &CSiftColSchema,
    cx: McxtRef<'_>,
    gm: &crate::f2::manifest::col_delta_overlay::CSiftColDeltaGranMap,
    views: &mut [crate::f2::storage::abi::structs::CColView],
    tids: Option<&mut [u64]>,
    n: c_int,
    gl: &super::sparse_gran::F2GroupLoadCtx,
) -> Result<(), SiftError> {
    use crate::manifest::col_delta_idx::patch::exports;
    let parent = exports::sift_rs_cdi_schema_parent(schema, cx)?;
    let views = &mut views[..schema.ncols()];
    exports::load_group_leaves(gm, Some(parent), |ls| {
        super::sparse_run::sift_rs_scan_group_load_leaves(gl, views, ls)
    })?;
    exports::sift_rs_cdi_patch_granule_att(gm, Some(parent), None, views, tids, n, cx)
}
