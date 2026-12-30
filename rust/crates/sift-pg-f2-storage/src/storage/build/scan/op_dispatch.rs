pub(super) use super::types::{
    CScanOp, CScanPgInfo, CSiftF2Spans, FLG_TIDS_UNNEEDED, SIFT_COLS_STR, sift_scan_pg_misc_cb_c,
    sift_scan_pg_set,
};
pub(super) use crate::f2::consts::{PG_INVALID_BLOCK, SIFT_DICT_KIND_STR};
pub(super) use crate::f2::storage::abi::base::CGranuleDesc;
pub(super) use crate::f2::storage::abi::consts::SIFT_DICT_KIND_FSST;
pub(super) use crate::f2::storage::abi::structs::{CSiftF2Rel, CSiftRowBuf};
pub(super) use crate::f2::storage::compact::runner::pg_try::{part_l0_head, pg_try};
use crate::f2::storage::store::op_dispatch::{pdel_has, pred_nleaves};
use crate::f2::storage::store::op_dispatch_scan::skip_kind_is_bloom;
pub(super) use crate::f2::storage::store::types::{
    CSiftGranuleView, pg_alloc0, pg_free, scan_mask_empty, scan_mask_intersect,
};
pub(super) use crate::f2::storage::store::types_scan::{CSiftDictPredCache, CSiftPartDict};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
pub use sift_abi::ffi::CItemPointerData as CItemPointer;
use sift_abi::pg::INVALID_BUFFER;
use sift_host::SiftError;
use sift_pg_col::host::types::CSiftPartReadPage;
unsafe extern "C" {
    pub(super) fn sift_cfstr_memo_open(cx: *mut sift_abi::HostMemCtx) -> bool;
    pub(super) fn sift_f2_filter_chunks(
        rel: *mut sift_abi::HostRel,
        s: *mut sift_abi::HostF2Scan,
        g: u32,
        lg: *mut c_void,
        v: *const c_void,
        pp: *const c_void,
        exceptions: *const bool,
        decided: *mut bool,
        active: *mut u64,
    ) -> u32;
    pub(super) fn sift_f2_sink_verdict(
        s: *const sift_abi::HostF2Scan,
        v: c_int,
        live: *mut u64,
        maybe: *mut u64,
        r: c_int,
        err: *mut sift_abi::SiftErrBuf,
    ) -> sift_abi::SiftStatus;
    #[cfg(feature = "testing")]
    static mut sift_f2_scan_stats: [i64; 15];
}
use crate::pg::externs::UnlockReleaseBuffer;
pub use crate::pg::externs::sift_host_pg_blk_read_copy;
#[inline]
pub(super) unsafe fn sift_part_read_nonnull_rows(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    gdesc: *const CGranuleDesc,
    col: c_int,
    out: *mut u16,
    cap: u16,
) -> u16 {
    unsafe {
        crate::host::sift_part_read_nonnull_rows(
            rel.cast(),
            part.cast(),
            gdesc.cast(),
            col,
            out,
            cap,
        )
    }
}
#[inline]
pub unsafe fn sift_part_dict_load(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    col: c_int,
    kind: c_int,
) -> *const CSiftPartDict {
    (unsafe { crate::host::sift_part_dict_load(rel.cast(), part, col, kind) }).cast()
}
pub(crate) use crate::host::{sift_dict_pred_prepare, sift_fsst_pred_prepare};
#[inline]
pub(super) unsafe fn sift_lazy_granule_load(
    rel: *mut sift_abi::HostRel,
    lg: *mut sift_abi::handles::SiftLazyGranule,
    chunks: *const c_int,
    n: c_int,
) -> u64 {
    unsafe { crate::host::sift_lazy_granule_load(rel.cast(), lg.cast(), chunks, n) }
}
#[inline]
pub(super) unsafe fn sift_lazy_granule_open_desc(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    g: u32,
    gd: *const CGranuleDesc,
    lg: *mut sift_abi::handles::SiftLazyGranule,
) {
    unsafe { crate::host::sift_lazy_granule_open_desc(rel.cast(), part.cast(), g, gd, lg.cast()) };
}
#[inline]
pub(super) unsafe fn sift_granule_open_part(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    rec: *const c_char,
    len: u32,
    desc: *const CGranuleDesc,
) -> CSiftGranuleView {
    {
        let _r =
            unsafe { crate::host::sift_granule_open_part(rel, part.cast(), rec, len, desc.cast()) };
        unsafe { core::ptr::read((&raw const _r)) }
    }
}
#[allow(clippy::too_many_arguments)]
#[inline]
pub(super) unsafe fn sift_f2_prefetch_window(
    rel: *mut sift_abi::HostRel,
    s: *mut sift_abi::HostF2Scan,
    pin: *mut c_void,
    pp: *const c_void,
    schema: *const c_void,
    dir: *const CGranuleDesc,
    zones: *const *const c_void,
    bound_zones: *const c_void,
    g0: u32,
    w: *mut c_void,
    tix: *const c_void,
    snap: *mut sift_abi::HostSnap,
    offer_zones: *mut *const c_void,
    offer_exc: *mut bool,
    px: *const sift_abi::HostPendingIndex,
) {
    unsafe {
        crate::host::sift_f2_prefetch_window(
            rel,
            s,
            pin.cast(),
            pp,
            schema.cast(),
            dir,
            zones.cast(),
            bound_zones.cast(),
            g0,
            w,
            tix,
            snap,
            offer_zones.cast(),
            offer_exc,
            px,
        )
    };
}
#[inline]
pub(super) unsafe fn sift_f2_call_sink(s: *mut sift_abi::HostF2Scan, b: *const c_void) {
    unsafe { crate::host::sift_f2_call_sink(s, b.cast()) };
}
#[inline]
pub(super) unsafe fn sift_f2_call_part_sink(
    s: *mut sift_abi::HostF2Scan,
    d: *const c_void,
    clean: bool,
    tids_unneeded: *mut bool,
) -> bool {
    unsafe { crate::host::sift_f2_call_part_sink(s, d.cast(), clean, tids_unneeded) }
}
#[inline]
pub(super) unsafe fn sift_f2_scan_point(
    rel: *mut sift_abi::HostRel,
    s: *const sift_abi::HostF2Scan,
    schema: *const c_void,
    pin: *mut c_void,
    patched: bool,
    cands: *mut c_void,
) -> *mut c_void {
    unsafe { crate::host::sift_f2_scan_point(rel, s, schema.cast(), pin.cast(), patched, cands) }
}
#[inline]
pub(super) unsafe fn sift_f2_part_dicts_answer(
    rel: *mut sift_abi::HostRel,
    s: *mut sift_abi::HostF2Scan,
    e: *const c_void,
    has_col_delta: bool,
    pin: *mut c_void,
    px: *const sift_abi::HostPendingIndex,
) -> bool {
    unsafe {
        crate::host::sift_f2_part_dicts_answer(rel, s, e.cast(), has_col_delta, pin.cast(), px)
    }
}
#[inline]
pub(super) unsafe fn sift_f2_zones_answer(
    rel: *mut sift_abi::HostRel,
    s: *mut sift_abi::HostF2Scan,
    pin: *mut c_void,
    e: *const c_void,
    has_col_delta: bool,
    d: *const c_void,
    px: *const sift_abi::HostPendingIndex,
) -> bool {
    unsafe {
        crate::host::sift_f2_zones_answer(rel, s, pin.cast(), e.cast(), has_col_delta, d.cast(), px)
    }
}
#[inline]
pub(super) unsafe fn sift_f2_scan_pinned_frontier(
    rel: *mut sift_abi::HostRel,
    s: *mut sift_abi::HostF2Scan,
    schema: *const c_void,
    pin: *mut c_void,
    pp: *const c_void,
    spans: *const c_void,
    nspans: c_int,
    px: *const sift_abi::HostPendingIndex,
    snap: *mut sift_abi::HostSnap,
) {
    unsafe {
        crate::host::sift_f2_scan_pinned_frontier(
            rel,
            s,
            schema.cast(),
            pin.cast(),
            pp,
            spans,
            nspans,
            px,
            snap,
        )
    };
}
pub(super) use crate::f2::storage::root::stor::gbuf::sift_f2_pin_hold;
#[inline]
pub(super) unsafe fn sift_f2_pin_unhold(pin: *mut sift_abi::handles::SiftF2PartPin) {
    unsafe { crate::f2::storage::root::stor::gbuf::sift_f2_pin_unhold(pin.cast()) };
}
#[inline]
pub(super) unsafe fn sift_f2_walk_units_frontier(
    rel: *mut sift_abi::HostRel,
    s: *mut c_void,
    plan: *const c_void,
    snap: *mut sift_abi::HostSnap,
    staged: *const u64,
    nstaged: c_int,
    fn_cb: *const c_void,
    arg: *mut c_void,
) {
    unsafe {
        crate::host::sift_f2_walk_units_frontier(
            rel,
            s,
            plan.cast(),
            snap,
            staged,
            nstaged,
            fn_cb,
            arg,
        )
    };
}
#[inline]
pub(super) unsafe fn sift_granule_tids_head(v: *const c_void, w: c_int, out: *mut u64) {
    unsafe { crate::host::sift_granule_tids_head(v.cast(), w, out) };
}
#[inline]
pub(super) unsafe fn sift_f2_scan_stride_mask(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    pp: *const c_void,
    g: u32,
    nrows: c_int,
    active: *mut u64,
) {
    unsafe { crate::host::sift_f2_scan_stride_mask(rel, part, pp, g, nrows, active) };
}
#[inline]
pub(super) unsafe fn sift_part_read_gdesc(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    g: u32,
) -> CGranuleDesc {
    {
        let _r = unsafe { crate::host::sift_part_read_gdesc(rel.cast(), part.cast(), g) };
        unsafe { core::ptr::read((&raw const _r)) }
    }
}
#[inline]
pub(super) unsafe fn sift_part_granule_dir(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
) -> *mut CGranuleDesc {
    (unsafe { crate::host::sift_part_granule_dir(rel.cast(), part) }).cast()
}
#[inline]
pub(super) unsafe fn sift_f2_deferred_load_elems(
    ctx: *mut c_void,
    leaf: c_int,
    elems: *const u16,
    nelems: c_int,
) {
    unsafe { crate::host::sift_f2_deferred_load_elems(ctx, leaf, elems, nelems) };
}
#[inline]
pub(super) unsafe fn sift_f2_deferred_leaf_zone(
    ctx: *mut c_void,
    leaf: c_int,
    zone_out: *mut c_void,
    nrows_out: *mut u32,
) -> bool {
    unsafe { crate::host::sift_f2_deferred_leaf_zone(ctx, leaf, zone_out.cast(), nrows_out) }
}
#[inline]
pub(super) unsafe fn sift_f2_scan_stride_begin(
    rel: *mut sift_abi::HostRel,
    s: *const sift_abi::HostF2Scan,
    pin: *mut c_void,
    pp: *mut c_void,
) {
    unsafe { crate::host::sift_f2_scan_stride_begin(rel, s, pin.cast(), pp) };
}
#[inline]
pub(super) unsafe fn sift_part_read_tstride(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    g: u32,
    n: *mut c_int,
) -> *mut c_void {
    unsafe { crate::host::sift_part_read_tstride(rel.cast(), part.cast(), g, n).cast() }
}
pub(crate) unsafe fn scan_pg_gran_stat(s: *mut sift_abi::HostF2Scan, field: c_int, add: u64) {
    unsafe {
        if field == 11 || field == 12 {
            let mut a = sift_pg_base::req!(CScanOp; s, u0: add);
            super::types::sift_scan_pg_misc_cb_c(if field == 11 { 14 } else { 15 }, &mut a);
            return;
        }
        let info = CScanPgInfo::load(s);
        if info.grans.is_null() {
            return;
        }
        let off: Option<usize> = match field {
            0..=10 => Some((field as usize) * 8),
            13 => Some(160),
            14 => Some(168),
            15 => Some(176),
            _ => None,
        };
        if let Some(byte_off) = off {
            {
                let ptr = info.grans.byte_add(byte_off).cast::<u64>();
                *ptr = (*ptr).wrapping_add(add);
            }
        }
    }
}
#[inline]
pub(crate) fn scan_pg_stat(field: c_int, add: u64) {
    #[cfg(feature = "testing")]
    {
        const IDX: [usize; 14] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 12, 13, 14];
        if field >= 0 && (field as usize) < IDX.len() {
            unsafe { sift_f2_scan_stats[IDX[field as usize]] += add as i64 };
        }
    }
    #[cfg(not(feature = "testing"))]
    {
        let _ = (field, add);
    }
}
use crate::f2::storage::abi::consts::{SIFT_L0_SLAB_MAGIC, SIFT_TSTRIDE_ROWS};
pub(super) const SIFT_PT_L0_SLAB_U32: u32 = 37;
pub(super) const SIFT_PT_DATA_U32: u32 = 4;
use crate::f2::consts::SIFT_IOS_SELECTIVE;
use sift_f2_l0::l0_wire::L0SlabPageHeader;
pub(super) unsafe extern "C" fn scan_part_match_cb(
    e: *const sift_f2_manifest::wire::SiftPartitionEntry,
    arg: *mut sift_abi::HostF2Scan,
) -> bool {
    let info = unsafe { CScanPgInfo::load(arg) };
    unsafe { crate::host::sift_f2_entry_meets_keys(e.cast(), info.keys_ptr.cast()) }
}
#[inline]
pub(crate) unsafe fn scan_pdel_has(px: *const sift_abi::HostPendingIndex, tid: u64) -> bool {
    unsafe { pdel_has(px, tid) }
}
pub(crate) unsafe fn dispatch_scan_misc(op: c_int, a: *mut CScanOp) {
    unsafe {
        let a = &mut *a;
        match op {
            1 => sift_f2_pin_unhold(a.pin.cast()),
            3 => {
                let sp = &*a.p0.cast::<CSiftF2Spans>();
                if sp.items != (&raw const sp.local).cast_mut().cast() {
                    pg_free(sp.items.cast());
                }
            }
            5 => {
                let cols = (*a.schema).cols;
                let d = &*cols.add(a.k as usize);
                a.n = if !a.p0.is_null() {
                    pred_nleaves(cols.cast(), a.p0.cast())
                } else {
                    0
                };
                a.b0 = d.lanes > 1;
                a.b1 = !d.path.is_null() && *d.path != 0;
                a.b2 = d.store == SIFT_COLS_STR;
            }
            7 => a.b0 = skip_kind_is_bloom(a.k),
            8 => {
                if let Ok(rp) = pg_alloc0(ptr::null_mut(), size_of::<CSiftPartReadPage>()) {
                    let part = a.part.cast_mut();
                    (*part).read_page = rp.cast();
                    (*part).read_page_mask = 0;
                }
            }
            9 => {
                let cf = &*a.p0.cast::<super::types::CSiftCfiltPred>();
                let dc = cf.part.cast::<CSiftDictPredCache>();
                a.b1 = !dc.is_null();
                if !dc.is_null() {
                    a.u0 = u64::from((*dc).n_matches);
                    a.u1 = u64::from((*dc).n_maybe);
                    a.u2 = u64::from(dc.cast::<u32>().read_unaligned());
                } else {
                    a.u0 = 0;
                    a.u1 = 0;
                    a.u2 = 0;
                }
            }
            11 => {
                let n = a.n.max(0) as usize;
                if a.b0 {
                    let sl = crate::guard::opt_slice(a.p0.cast::<u64>(), n.div_ceil(64));
                    a.b1 = scan_mask_empty(sl, n);
                } else {
                    let dst = crate::guard::opt_slice_mut(a.p1.cast::<u64>(), n.div_ceil(64));
                    scan_mask_intersect(a.p0.cast(), dst, n);
                }
            }
            12 => {
                let tid = &*a.p0.cast::<CItemPointer>();
                let blk = (u64::from(tid.bi_hi) << 16) | u64::from(tid.bi_lo);
                a.u0 = (blk << 16) | u64::from(tid.ip_posid);
            }
            _ => sift_scan_pg_misc_cb_c(op, a),
        }
    }
}
pub(super) fn scan_read_tstride(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    g: u32,
    nrows: c_int,
) -> Result<
    (
        *mut crate::f2::storage::build::proj_scan::CTimeStride,
        c_int,
    ),
    SiftError,
> {
    let mut n: c_int = 0;
    let np = &raw mut n;
    let strides = unsafe { pg_try(move || sift_part_read_tstride(rel, part, g, np))? };
    let want = (nrows + SIFT_TSTRIDE_ROWS - 1) / SIFT_TSTRIDE_ROWS;
    if n != want {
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
    rel: *mut sift_abi::HostRel,
    part_id: u32,
    blk: u32,
    out_buf: &mut [u8],
) -> Result<(bool, u32, u64, c_int), SiftError> {
    let mut pg_buf = [0u8; 8192];
    sift_pg_base::guard::call_host(|eb| unsafe {
        sift_host_pg_blk_read_copy(rel, blk, ptr::null_mut(), pg_buf.as_mut_ptr().cast(), eb)
    })?;
    let pgp = pg_buf.as_ptr();
    let dst = out_buf.as_mut_ptr();
    unsafe {
        pg_try(move || {
            crate::f2::manifest::rt::io_meta::sift_page_expect(
                rel,
                pgp,
                blk,
                SIFT_PT_L0_SLAB_U32,
                0,
                part_id,
            );
            let data = crate::f2::storage::part::base::format_abi::sift_r3_pf_page_data(
                pgp.cast_mut().cast(),
            );
            let sl = data.cast::<L0SlabPageHeader>();
            let bad = (*sl).magic != SIFT_L0_SLAB_MAGIC
                || !crate::f2::storage::l0::delvec_wire::sift_l0_slab_sum_ok(pgp.cast(), false);
            let link_blk = (*sl).link_blk;
            if bad {
                (true, link_blk, 0, 0)
            } else {
                let used = crate::f2::storage::part::base::format_abi::sift_r3_pf_page_get_used(
                    pgp.cast(),
                );
                sift_pg_base::guard::copy_opt(data.cast::<u8>(), dst, used as usize);
                (
                    false,
                    link_blk,
                    u64::from(used),
                    c_int::from((*sl).nbatches),
                )
            }
        })
    }
}

pub(super) fn scan_prefetch_pages(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    pages: &[u64],
) -> Result<(), SiftError> {
    if pages.is_empty() {
        return Ok(());
    }
    let np = pages.len();
    let mut reqs = Vec::with_capacity(np);
    for &p in pages {
        let blk = unsafe { crate::f2::storage::part::base::read::sift_part_page_block(part, p) };
        reqs.push(crate::f2::manifest::rt::io_meta::CSiftBlockReq {
            blkno: blk,
            logical_page: p as u32,
            ..sift_pg_base::zero::FromZeros::new_zeroed()
        });
    }
    let mut ios: crate::f2::manifest::rt::io_meta::CSiftExtentReadStream =
        sift_pg_base::zero::FromZeros::new_zeroed();
    let ios_p = &raw mut ios;
    let reqs_p = reqs.as_ptr();
    let (pgen, pid) = unsafe {
        crate::f2::storage::abi::PartViewRef::from_ptr(part)
            .map_or((0, 0), |pv| (pv.part_gen(), pv.part_id()))
    };
    unsafe {
        pg_try(move || {
            crate::f2::manifest::rt::io_meta::sift_ios_begin_reqs(
                ios_p,
                rel,
                reqs_p,
                np as u32,
                SIFT_PT_DATA_U32,
                pgen,
                pid,
                SIFT_IOS_SELECTIVE as u32,
            );
        })?;
    }
    let mut res = Ok(());
    loop {
        let mut meta: crate::f2::manifest::rt::io_meta::CSiftIoBufMeta =
            sift_pg_base::zero::FromZeros::new_zeroed();
        let mp = &raw mut meta;
        match unsafe { pg_try(move || crate::f2::manifest::rt::io_meta::sift_ios_next(ios_p, mp)) }
        {
            Ok(buf) if buf != INVALID_BUFFER => {
                if let Err(e) = unsafe { pg_try(move || UnlockReleaseBuffer(buf)) } {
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
    let _ = unsafe {
        pg_try(move || {
            crate::f2::manifest::rt::io_meta::sift_ios_end(ios_p);
        })
    };
    res
}
#[allow(clippy::too_many_arguments)]
pub(super) fn scan_sparse_preload_zones(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    zs: *const crate::f2::storage::abi::base::CSecDirEntry,
    schema: *const sift_pg_table::types::CSiftColSchema,
    s: *mut sift_abi::HostF2Scan,
    gids: *const u32,
    ng: u32,
    pred_z: *mut crate::f2::storage::l0::zone_verdict::SiftZone,
    has_pred_z: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            let info = CScanPgInfo::load(s);
            crate::host::sift_f2_sparse_preload_zones(
                rel,
                part.cast(),
                zs.cast(),
                schema.cast(),
                info.preds.cast(),
                info.npreds,
                gids,
                ng,
                pred_z.cast(),
                has_pred_z,
            );
        })
    }
}
pub(super) fn scan_prune_preload_zones(
    rel: *mut sift_abi::HostRel,
    s: *mut sift_abi::HostF2Scan,
    part: *const sift_pg_col::host::types::CSiftPart,
    zs: *const crate::f2::storage::abi::base::CSecDirEntry,
) -> Result<*mut *const crate::f2::storage::l0::zone_verdict::SiftZone, SiftError> {
    unsafe {
        pg_try(move || {
            let info = CScanPgInfo::load(s);
            crate::host::sift_f2_prune_preload_zones(
                rel,
                info.zones.cast(),
                info.nzones,
                part.cast(),
                zs.cast(),
                ptr::null_mut(),
            )
            .cast()
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub(super) fn scan_zones_filter_batch(
    rel: *mut sift_abi::HostRel,
    s: *mut sift_abi::HostF2Scan,
    schema: *const sift_pg_table::types::CSiftColSchema,
    part: *const sift_pg_col::host::types::CSiftPart,
    zs: *const crate::f2::storage::abi::base::CSecDirEntry,
    zone_by_leaf: *const *const crate::f2::storage::l0::zone_verdict::SiftZone,
    gids: *const u32,
    gds: *const CGranuleDesc,
    ng: u32,
    exc: *const crate::f2::storage::abi::base::CVariantExcSummary,
    nexc: c_int,
) -> Result<*const bool, SiftError> {
    unsafe {
        pg_try(move || {
            crate::host::sift_f2_zones_filter_batch(
                rel,
                s,
                schema.cast(),
                part.cast(),
                zs.cast(),
                zone_by_leaf.cast(),
                gids,
                gds.cast(),
                ng,
                exc.cast(),
                nexc,
            )
            .cast_const()
            .cast()
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub(super) fn scan_zones_exclude_part(
    rel: *mut sift_abi::HostRel,
    s: *mut sift_abi::HostF2Scan,
    schema: *const sift_pg_table::types::CSiftColSchema,
    part: *const sift_pg_col::host::types::CSiftPart,
    zs: *const crate::f2::storage::abi::base::CSecDirEntry,
    zone_by_leaf: *const *const crate::f2::storage::l0::zone_verdict::SiftZone,
    g: u32,
    nrows: u32,
    exc: *const crate::f2::storage::abi::base::CVariantExcSummary,
    nexc: c_int,
) -> Result<bool, SiftError> {
    unsafe {
        pg_try(move || {
            crate::host::sift_f2_zones_exclude_part(
                rel,
                s,
                schema.cast(),
                part.cast(),
                zs.cast(),
                zone_by_leaf.cast(),
                g,
                nrows,
                exc.cast(),
                nexc,
            )
        })
    }
}
pub(super) fn scan_read_part_dv(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    desc: *const crate::f2::storage::abi::structs::CSiftPartDesc,
    part_id: u32,
) -> Result<*mut crate::f2::storage::l0::delvec::CDv, SiftError> {
    unsafe {
        pg_try(move || {
            let all_dir = sift_part_granule_dir(rel, part);
            let ng = crate::f2::storage::abi::PartViewRef::from_ptr(part)
                .map_or(0, |pv| pv.ngranules() as usize);
            let mut dv = ptr::null_mut();
            if let Ok(rows_p) = crate::f2::storage::common::pg_alloc_in(
                crate::f2::storage::col_delta::sift_cd_pg_mcxt_op(0, ptr::null_mut()),
                ng.max(1) * size_of::<u16>(),
                false,
            ) {
                let rp = rows_p.cast::<u16>();
                for gg in 0..ng {
                    *rp.add(gg) = (*all_dir.add(gg)).nrows;
                }
                dv = crate::f2::storage::l0::delvec::api::sift_dv_read(
                    rel,
                    desc.cast(),
                    part_id,
                    rp,
                );
                crate::c::sift_host_free(rp);
            }
            crate::c::sift_host_free(all_dir);
            dv
        })
    }
}
pub(super) fn scan_call_gran_sink(
    s: *mut sift_abi::HostF2Scan,
    offer: *const crate::host::CSiftF2GranOffer,
) -> Result<bool, SiftError> {
    unsafe {
        pg_try(move || {
            let info = CScanPgInfo::load(s);
            let call_old = if !info.caller_cx.is_null() {
                crate::f2::storage::col_delta::sift_cd_pg_mcxt_op(2, info.caller_cx)
            } else {
                ptr::null_mut()
            };
            let f: unsafe extern "C" fn(*mut c_void, *const crate::host::CSiftF2GranOffer) -> bool =
                *(&raw const info.gran_sink).cast();
            let res = f(info.gran_arg, offer);
            if !info.caller_cx.is_null() {
                let _ = crate::f2::storage::col_delta::sift_cd_pg_mcxt_op(2, call_old);
            }
            res
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub(super) fn scan_cdi_patch_granule(
    schema: *const sift_pg_table::types::CSiftColSchema,
    cx: *mut sift_abi::HostMemCtx,
    gm: *const crate::f2::manifest::col_delta_overlay::CSiftColDeltaGranMap,
    views: *mut crate::f2::storage::abi::structs::CColView,
    tids: *mut u64,
    n: c_int,
    has_group_cb: bool,
    gl: *mut super::sparse_gran::F2GroupLoadCtx,
) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            let cb = if has_group_cb {
                super::sparse_run::sift_rs_scan_group_load_leaves as *const u8
            } else {
                ptr::null()
            };
            let parent = crate::f2::manifest::fm_entry::sift_cdi_schema_parent(schema, cx);
            crate::f2::manifest::fm_entry::sift_cdi_patch_granule(
                gm.cast(),
                (*schema).ncols,
                parent,
                views.cast(),
                tids,
                n,
                cx,
                cb.cast(),
                gl.cast(),
            );
        })
    }
}
