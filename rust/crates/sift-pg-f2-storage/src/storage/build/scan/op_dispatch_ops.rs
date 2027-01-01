use super::op_dispatch::*;
use super::types::{
    CConjunctInit, CGranuleWindow, CPartPreds, CScanBatchView, CScanPgInfo, CSiftCfiltPred, CSiftLazyGranule,
    CSiftPointCands,
};
use crate::f2::storage::abi::ColSchemaRef;
use crate::f2::storage::abi::granule::CGranuleView;
use crate::f2::storage::abi::structs::{CColView, CSiftF2PartPin, CSiftPartitionEntry};
use crate::f2::storage::col_delta::CPlanSnapshotPrefix;
use crate::f2::storage::compact::runner::pg_try::pg_try;
use crate::f2::storage::l0::delvec::CDvGran;
use crate::f2::storage::l0::ops::slab::read_slab;
use crate::f2::storage::l0::ops::stage_exports;
use crate::f2::storage::l0::rows::{LentRows, lend};
use crate::f2::storage::l0::uniq::probe::{UniqLookup, unique_lookup};
use crate::f2::storage::l0::zone_verdict::SiftZone;
use crate::f2::storage::part::skip_probe::{CSkipQuery, CSkipReader};
use crate::f2::storage::root::trampolines;
use crate::host;
use crate::manifest::col_delta_overlay::CSiftColDeltaGranMap;
use core::ffi::{c_int, c_void};
use core::ptr::{self, from_mut, from_ref};
use sift_abi::{HostF2Scan, HostIndexScan, HostPendingIndex, HostRel, HostSnap};
use sift_f2_l0::rows::Rows;
use sift_f2_l0::rows::batch::Pick;
use sift_host::SiftError;
use sift_pg_base::pg::McxtRef;
use sift_pg_col::host::types::{CColPred, CSiftPart, CTidIndexEntry};
use sift_pg_table::rows::new_rows;
use sift_pg_table::types::{CPartDesc, CSiftColDeltaPartMap};
#[inline]
fn opt_px(px: Option<&HostPendingIndex>) -> *const HostPendingIndex {
    px.map_or(ptr::null_mut(), HostPendingIndex::as_ptr).cast_const()
}
#[inline]
fn opt_snap(snap: Option<&HostSnap>) -> *mut HostSnap {
    snap.map_or(ptr::null_mut(), HostSnap::as_ptr)
}
pub(super) fn scan_read_nonnull_rows(
    rel: &HostRel,
    part: &CSiftPart,
    gdesc: &CGranuleDesc,
    col: c_int,
    out: &mut [u16],
) -> Result<c_int, SiftError> {
    let (dst, cap) = (out.as_mut_ptr(), out.len() as u16);
    unsafe {
        pg_try(move || {
            c_int::from(host::sift_part_read_nonnull_rows(
                rel.as_ptr(),
                from_ref(part).cast(),
                from_ref(gdesc).cast(),
                col,
                dst,
                cap,
            ))
        })
    }
}
pub(super) fn scan_skip_open(rel: &HostRel, part: &CSiftPart) -> Result<*mut CSkipReader, SiftError> {
    unsafe { pg_try(move || trampolines::sift_skip_open(rel.as_ptr(), part)) }
}
pub(super) fn scan_skip_query(
    s: &HostF2Scan,
    schema: &CSiftColSchema,
    col: c_int,
    pred_idx: usize,
    skip: &mut CSkipReader,
    pred: &CColPred,
    dict_cache: Option<&CSiftDictPredCache>,
) -> Result<*mut CSkipQuery, SiftError> {
    let (skip_ptr, dc_ptr) = (from_mut(skip), opt_ptr(dict_cache));
    unsafe {
        pg_try(move || {
            let info = CScanPgInfo::load(s);
            let col_def = ColSchemaRef::from_ref(schema).col_ptr(col as usize).unwrap_or(ptr::null());
            let pset = info.psets.byte_add(pred_idx * 88);
            trampolines::sift_skip_query(skip_ptr, col_def.cast(), from_ref(pred).cast(), dc_ptr, pset.cast())
        })
    }
}
pub(super) fn scan_skip_probe_kind(
    rel: &HostRel,
    part: &CSiftPart,
    skip: &mut CSkipReader,
    sq: &mut CSkipQuery,
    g: u32,
    no_nulls: bool,
) -> Result<(c_int, c_int), SiftError> {
    let (skip_ptr, sq_ptr) = (from_mut(skip), from_mut(sq));
    unsafe {
        pg_try(move || {
            let mut kind: c_int = 0;
            (trampolines::sift_skip_probe_kind(rel, part, skip_ptr, sq_ptr, g, no_nulls, &mut kind), kind)
        })
    }
}
pub(super) fn scan_lazy_granule_load(
    rel: &HostRel,
    lg: &mut CSiftLazyGranule,
    chunks: &[c_int],
) -> Result<u64, SiftError> {
    let (lg_ptr, ptr, len) = (from_mut(lg), chunks.as_ptr(), chunks.len() as c_int);
    unsafe { pg_try(move || host::sift_lazy_granule_load(rel.as_ptr(), lg_ptr.cast(), ptr, len)) }
}
pub(super) fn scan_granule_open_part(
    rel: &HostRel,
    part: &CSiftPart,
    rec: &[u8],
    desc: &CGranuleDesc,
) -> Result<CSiftGranuleView, SiftError> {
    unsafe {
        pg_try(move || {
            let r = host::sift_granule_open_part(
                rel.as_ptr(),
                from_ref(part).cast(),
                rec.as_ptr().cast(),
                rec.len() as u32,
                from_ref(desc).cast(),
            );
            ptr::read(&raw const r)
        })
    }
}
pub(super) fn scan_cfstr_memo_open(cx: McxtRef<'_>) -> Result<(), SiftError> {
    // SAFETY: `sift_cfstr_memo_open` uses `MCXT_ALLOC_NO_OOM` and cannot longjmp.
    if unsafe { sift_cfstr_memo_open(cx.as_ptr()) } {
        Ok(())
    } else {
        Err(SiftError::oom("out of memory", String::new()))
    }
}
pub(super) fn scan_call_sink(s: &HostF2Scan, batch: &CScanBatchView) -> Result<(), SiftError> {
    unsafe { pg_try(move || host::sift_f2_call_sink(s.as_ptr(), from_ref(batch).cast())) }
}
pub(super) fn scan_dv_mask64(dg: &CDvGran, snap: Option<&HostSnap>, dead: &mut [u64]) -> Result<bool, SiftError> {
    let (dst, snap_ptr) = (dead.as_mut_ptr(), opt_snap(snap));
    unsafe { pg_try(move || crate::f2::storage::l0::delvec::api::sift_dv_mask64(dg, snap_ptr, dst) != 0) }
}
pub(super) fn scan_lazy_granule_open_desc(
    rel: &HostRel,
    part: &CSiftPart,
    g: u32,
    gd: &CGranuleDesc,
    lg: &mut CSiftLazyGranule,
) -> Result<(), SiftError> {
    let lg_ptr = from_mut(lg);
    unsafe {
        pg_try(move || {
            host::sift_lazy_granule_open_desc(rel.as_ptr().cast(), from_ref(part).cast(), g, gd, lg_ptr.cast())
        })
    }
}
pub(super) fn scan_pin_zones(
    rel: &HostRel,
    pin: &mut CSiftF2PartPin,
    col: c_int,
) -> Result<*const SiftZone, SiftError> {
    let pin_ptr = from_mut(pin);
    unsafe { pg_try(move || trampolines::sift_f2_pin_zones(rel.as_ptr(), pin_ptr.cast(), col).cast()) }
}
pub(super) fn scan_pin_tidx(rel: &HostRel, pin: &mut CSiftF2PartPin) -> Result<*const CTidIndexEntry, SiftError> {
    let pin_ptr = from_mut(pin);
    unsafe { pg_try(move || crate::f2::storage::l0::gbuf::gbuf::sift_f2_pin_tidx(rel.as_ptr(), pin_ptr.cast()).cast()) }
}
pub(super) fn scan_pin_dv_granule(
    rel: &HostRel,
    pin: &mut CSiftF2PartPin,
    g: u32,
) -> Result<*const CDvGran, SiftError> {
    let pin_ptr = from_mut(pin);
    unsafe {
        pg_try(move || crate::f2::storage::l0::gbuf::dv::sift_f2_pin_dv_granule(rel.as_ptr(), pin_ptr.cast(), g).cast())
    }
}
pub(super) fn scan_zones_exclude(
    rel: &HostRel,
    s: &HostF2Scan,
    schema: &CSiftColSchema,
    pin: &mut CSiftF2PartPin,
    g: u32,
    nrows: u32,
    exc: &[CVariantExcSummary],
) -> Result<bool, SiftError> {
    let pin_ptr = from_mut(pin);
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            host::sift_f2_zones_exclude(
                rel.as_ptr(),
                s.as_ptr(),
                from_ref(schema).cast(),
                pin_ptr.cast(),
                g,
                nrows,
                slice_ptr(exc),
                exc.len() as c_int,
            )
        })?
    }
}
pub(super) fn scan_dyn_prune_granule(
    rel: &HostRel,
    s: &HostF2Scan,
    schema: &CSiftColSchema,
    pin: &mut CSiftF2PartPin,
    g: u32,
    gm: Option<&CSiftColDeltaGranMap>,
) -> Result<c_int, SiftError> {
    let (pin_ptr, gm_ptr) = (from_mut(pin), opt_ptr(gm));
    pg_try(move || {
        let info = CScanPgInfo::load(s);
        crate::f2::storage::store::scan_rows::sift_f2_dyn_prune_granule(
            rel,
            schema,
            pin_ptr,
            info.dyn_preds.cast(),
            info.ndyn_preds,
            g,
            gm_ptr,
            false,
        )
    })
}
pub(super) fn scan_call_part_sink(
    s: &HostF2Scan,
    desc: Option<&CSiftPartDesc>,
    clean: bool,
) -> Result<bool, SiftError> {
    let desc_ptr = opt_ptr(desc);
    unsafe {
        pg_try(move || {
            let mut tids_unneeded = CScanPgInfo::load(s).flag(FLG_TIDS_UNNEEDED);
            let r = host::sift_f2_call_part_sink(s.as_ptr(), desc_ptr, clean, &mut tids_unneeded);
            sift_scan_pg_set(s.as_ptr(), 1, usize::from(tids_unneeded));
            r
        })
    }
}
pub(super) fn scan_point(
    rel: &HostRel,
    s: &HostF2Scan,
    schema: &CSiftColSchema,
    pin: &mut CSiftF2PartPin,
    patched: bool,
    pc: &mut CSiftPointCands,
) -> Result<*mut c_void, SiftError> {
    let (pin_ptr, pc_ptr) = (from_mut(pin), from_mut(pc));
    unsafe {
        pg_try(move || {
            host::sift_f2_scan_point(
                rel.as_ptr(),
                s.as_ptr(),
                from_ref(schema).cast(),
                pin_ptr.cast(),
                patched,
                pc_ptr.cast(),
            )
        })
    }
}
pub(super) fn scan_pin_hold(
    rel: &HostRel,
    desc: &CSiftPartDesc,
    part_id: u32,
) -> Result<super::op_dispatch::PinGuard, SiftError> {
    super::op_dispatch::PinGuard::hold(rel, desc, part_id)
}
pub(super) fn scan_maint_note_part(rel: &HostRel, e: &CSiftPartitionEntry) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::storage::compact::runner::vac::maint_api::sift_f2_maint_note_parts(rel.as_ptr(), e, 1, false)
        })
    }
}
pub(super) fn scan_pending_index_head(
    rel: &HostRel,
    part_id: u64,
    pd_head: u32,
    snap: Option<&HostSnap>,
    staged_px: Option<&HostPendingIndex>,
) -> Result<*mut HostPendingIndex, SiftError> {
    let (snap_ptr, staged_ptr) = (opt_snap(snap), opt_px(staged_px));
    unsafe {
        pg_try(move || {
            crate::f2::storage::root::entry::sift_f2_pending_index_head(
                rel.as_ptr(),
                part_id,
                pd_head,
                snap_ptr,
                staged_ptr,
            )
            .cast()
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub(super) fn scan_decode_view(
    schema: &CSiftColSchema,
    gv: &CGranuleView,
    views: &mut [CColView],
    leaf: c_int,
    n: c_int,
    want_dict: bool,
    want_payloads: bool,
    rows: Option<&[u16]>,
) -> Result<(), SiftError> {
    let vslot = from_mut(&mut views[leaf as usize]);
    let (rp, nr) = rows.map_or((ptr::null(), 0), |r| (r.as_ptr(), r.len() as c_int));
    unsafe {
        pg_try(move || {
            if (*vslot).isnull.is_null() {
                let col_def = ColSchemaRef::from_ref(schema).col_ptr(leaf as usize).unwrap_or(ptr::null());
                *vslot = crate::f2::storage::root::view::sift_f2_decode_view(
                    col_def.cast(),
                    from_ref(gv).cast_mut(),
                    leaf,
                    n,
                    want_dict,
                    rp,
                    nr,
                );
            }
            if want_payloads {
                crate::f2::storage::root::view::sift_f2_decode_payloads(from_ref(gv).cast_mut(), leaf, vslot);
            }
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub(super) fn scan_decode_views(
    s: &HostF2Scan,
    schema: &CSiftColSchema,
    gv: &CGranuleView,
    decided: Option<&[bool]>,
    n: c_int,
    rows: Option<&[u16]>,
    views: &mut [CColView],
) -> Result<(), SiftError> {
    let (rp, nr) = rows.map_or((ptr::null(), 0), |r| (r.as_ptr(), r.len() as c_int));
    let views_ptr = views.as_mut_ptr();
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            if let Some(dec) = decided {
                host::sift_f2_scan_decode_pred_views(
                    s.as_ptr(),
                    from_ref(schema).cast(),
                    from_ref(gv).cast(),
                    dec.as_ptr(),
                    n,
                    rp,
                    nr,
                    views_ptr.cast(),
                )
            } else {
                host::sift_f2_scan_decode_payload_views(
                    s.as_ptr(),
                    from_ref(schema).cast(),
                    from_ref(gv).cast(),
                    n,
                    rp,
                    nr,
                    views_ptr.cast(),
                )
            }
        })?
    }
}
pub(super) fn scan_granule_tids_head(gv: &CGranuleView, lim: c_int, out: &mut [u64]) -> Result<(), SiftError> {
    let dst = out.as_mut_ptr();
    unsafe { pg_try(move || host::sift_granule_tids_head(from_ref(gv).cast(), lim, dst)) }
}
pub(super) fn scan_sink_verdict(
    s: &HostF2Scan,
    verdict: c_int,
    live: &mut [u64],
    maybe: &mut [u64],
    r: c_int,
) -> Result<(), SiftError> {
    sift_pg_base::guard::call_host(|eb| unsafe {
        sift_f2_sink_verdict(s.as_ptr(), verdict, live.as_mut_ptr(), maybe.as_mut_ptr(), r, eb)
    })
}
pub(super) fn scan_part_open_desc<'a>(
    rel: &HostRel,
    desc: &CSiftPartDesc,
    part_id: u32,
    _cx: sift_pg_base::pg::McxtRef<'a>,
) -> Result<&'a mut CSiftPart, SiftError> {
    let p = unsafe {
        pg_try(move || {
            crate::f2::storage::part::base::api::sift_part_open_desc(rel.as_ptr(), from_ref(desc).cast(), part_id)
        })?
    };
    unsafe { p.as_mut() }.ok_or_else(|| SiftError::corrupt_data("part_open_desc returned null"))
}
pub(super) fn scan_part_read_gdesc(rel: &HostRel, part: &CSiftPart, g: u32) -> Result<CGranuleDesc, SiftError> {
    unsafe {
        pg_try(move || {
            let r = host::sift_part_read_gdesc(rel.as_ptr().cast(), from_ref(part).cast(), g);
            ptr::read(&raw const r)
        })
    }
}
pub(super) fn scan_pin_is_cached(rel: &HostRel, desc: &CSiftPartDesc) -> Result<bool, SiftError> {
    unsafe {
        pg_try(move || {
            let st = crate::f2::storage::store::sift_f2_store_open(rel.as_ptr());
            crate::f2::storage::l0::gbuf::pin_cache::sift_f2_pin_is_cached(rel, st, from_ref(desc).cast())
        })
    }
}
pub(super) fn scan_seed_filter(
    rel: &HostRel,
    part: &CSiftPart,
    desc: &CSiftPartDesc,
    s: &HostF2Scan,
) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            let info = CScanPgInfo::load(s);
            crate::f2::storage::part::marks::sift_f2_seed_filter(
                rel,
                part,
                from_ref(desc).cast(),
                info.preds,
                info.npreds,
                info.lf_ptr,
            );
        })
    }
}
pub(super) fn scan_point_cands_verify(
    s: &HostF2Scan,
    gv: &CGranuleView,
    cand: &mut [u16],
) -> Result<(c_int, c_int), SiftError> {
    let (cand_ptr, ncand) = (cand.as_mut_ptr(), cand.len() as c_int);
    unsafe {
        pg_try(move || {
            let info = CScanPgInfo::load(s);
            let n = crate::f2::storage::part::point_dir::candidates::sift_point_cands_verify(
                info.cands.cast(),
                from_ref(gv).cast(),
                cand_ptr,
                ncand,
            );
            (n, (*info.cands).pred_idx)
        })
    }
}
pub(super) fn scan_dict_pred_load(
    rel: &HostRel,
    part: &CSiftPart,
    col: c_int,
    cf: &mut CSiftCfiltPred,
    pred: &CColPred,
    is_fsst: bool,
) -> Result<(bool, u64), SiftError> {
    let cf_ptr = from_mut(cf);
    unsafe {
        pg_try(move || {
            let kind = if is_fsst { SIFT_DICT_KIND_FSST } else { SIFT_DICT_KIND_STR };
            let dict = sift_part_dict_load(rel.as_ptr(), part, col, kind as i32);
            let cf = &mut *cf_ptr;
            let loaded = !dict.is_null();
            let mut count = 0u64;
            if loaded && !is_fsst {
                let dc = sift_dict_pred_prepare(from_ref(pred).cast(), (*dict).n, (*dict).off, (*dict).bytes);
                cf.part = dc.cast();
                let dcr = &*dc.cast::<CSiftDictPredCache>();
                count = u64::from(dcr.n_matches) + u64::from(dcr.n_maybe);
            } else if loaded {
                cf.fsst_part = sift_fsst_pred_prepare((*dict).fsst, from_ref(pred).cast());
            }
            (loaded, count)
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub(super) fn scan_exc_blocks_pred(
    rel: &HostRel,
    pin: Option<&mut CSiftF2PartPin>,
    part: &CSiftPart,
    schema: &CSiftColSchema,
    col: c_int,
    pred: &CColPred,
    exc: &[CVariantExcSummary],
    g: u32,
    part_level: bool,
) -> Result<bool, SiftError> {
    let pin_ptr = pin.map_or(ptr::null_mut(), |p| from_mut(p).cast());
    let (exc_ptr, nexc) = (slice_ptr(exc), exc.len() as c_int);
    unsafe {
        pg_try(move || {
            let col_def = ColSchemaRef::from_ref(schema).col_ptr(col as usize).unwrap_or(ptr::null());
            if part_level {
                trampolines::sift_f2_exc_blocks_part_pred(rel, part, col_def, pred, exc_ptr, nexc, col)
            } else {
                crate::f2::storage::part::pin_scan::sift_f2_exc_blocks_pred(
                    crate::f2::storage::part::pin_scan::SiftF2ExcBlocksPredArgs {
                        rel: rel.as_ptr(),
                        pin: pin_ptr,
                        part,
                        def: col_def,
                        pred,
                        ex: exc_ptr,
                        nex: nexc,
                        g,
                        col,
                    },
                )
            }
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub(super) fn scan_prefetch_window(
    rel: &HostRel,
    s: &HostF2Scan,
    pin: &mut CSiftF2PartPin,
    gdir: Option<&CGranuleDesc>,
    pp: &CPartPreds,
    schema: &CSiftColSchema,
    g0: u32,
    snap: Option<&HostSnap>,
    px: Option<&HostPendingIndex>,
    zones: &[*const SiftZone],
    bound_zones: Option<&SiftZone>,
    win: &mut CGranuleWindow,
    tix: Option<&CTidIndexEntry>,
    offer_zones: &mut [*const SiftZone],
    offer_exc: &mut [bool],
) -> Result<(), SiftError> {
    let (pin_ptr, win_ptr, oz_ptr, oe_ptr) =
        (from_mut(pin), from_mut(win), offer_zones.as_mut_ptr(), offer_exc.as_mut_ptr());
    let (gdir_ptr, bz_ptr, tix_ptr, snap_ptr, px_ptr) =
        (opt_ptr(gdir), opt_ptr(bound_zones), opt_ptr(tix), opt_snap(snap), opt_px(px));
    unsafe {
        pg_try(move || {
            host::sift_f2_prefetch_window(
                rel.as_ptr(),
                s.as_ptr(),
                pin_ptr.cast(),
                from_ref(pp).cast(),
                from_ref(schema).cast(),
                gdir_ptr,
                zones.as_ptr().cast(),
                bz_ptr,
                g0,
                win_ptr.cast(),
                tix_ptr,
                snap_ptr,
                oz_ptr.cast(),
                oe_ptr,
                px_ptr,
            );
        })
    }
}
pub(super) fn scan_afilt_init(s: &HostF2Scan, init: &mut [CConjunctInit], reset: bool) -> Result<(), SiftError> {
    let init_ptr = init.as_mut_ptr();
    unsafe {
        pg_try(move || {
            let info = CScanPgInfo::load(s);
            let af = &mut *info.lf_ptr.cast::<host::SiftAdaptiveFilter>();
            for (k, st) in sift_pg_base::guard::opt_slice(af.st, info.npreds.max(0) as usize).iter().enumerate() {
                let dst = &mut *init_ptr.add(k);
                (dst.col, dst.barrier_group, dst.io_bytes_row) = (st.col, st.barrier_group, st.io);
                if !reset {
                    (dst.pass_prior, dst.cpu_ns_row) = (st.pass, st.cpu);
                }
            }
            if reset {
                host::sift_afilt_reset(af, init_ptr.cast(), af.io_cold);
            }
        })
    }
}
pub(super) fn scan_stride_begin_and_seed(
    rel: &HostRel,
    s: &HostF2Scan,
    pin: &mut CSiftF2PartPin,
    part: &CSiftPart,
    desc: &CPartDesc,
    pp: &mut CPartPreds,
) -> Result<(), SiftError> {
    let (pin_ptr, pp_ptr) = (from_mut(pin), from_mut(pp));
    unsafe {
        pg_try(move || {
            host::sift_f2_scan_stride_begin(rel.as_ptr(), s.as_ptr(), pin_ptr.cast(), pp_ptr.cast());
            let info = CScanPgInfo::load(s);
            if !info.flag(super::types::FLG_AF_SEEN_ANY) {
                crate::f2::storage::part::marks::sift_f2_seed_filter(
                    rel,
                    part,
                    from_ref(desc).cast(),
                    info.preds,
                    info.npreds,
                    info.lf_ptr,
                );
            }
        })
    }
}
pub(super) fn scan_part_dicts_answer(
    rel: &HostRel,
    s: &HostF2Scan,
    e: &CSiftPartitionEntry,
    has_cd: bool,
    pin: &mut CSiftF2PartPin,
    px: Option<&HostPendingIndex>,
) -> Result<bool, SiftError> {
    let (pin_ptr, px_ptr) = (from_mut(pin), opt_px(px));
    unsafe {
        pg_try(move || {
            host::sift_f2_part_dicts_answer(
                rel.as_ptr(),
                s.as_ptr(),
                from_ref(e).cast(),
                has_cd,
                pin_ptr.cast(),
                px_ptr,
            )
        })
    }
}
pub(super) fn scan_zones_answer(
    rel: &HostRel,
    s: &HostF2Scan,
    pin: &mut CSiftF2PartPin,
    e: &CSiftPartitionEntry,
    has_cd: bool,
    desc: &CSiftPartDesc,
    px: Option<&HostPendingIndex>,
) -> Result<bool, SiftError> {
    let (pin_ptr, px_ptr) = (from_mut(pin), opt_px(px));
    unsafe {
        pg_try(move || {
            host::sift_f2_zones_answer(
                rel.as_ptr(),
                s.as_ptr(),
                pin_ptr.cast(),
                from_ref(e).cast(),
                has_cd,
                from_ref(desc).cast(),
                px_ptr,
            )
        })
    }
}
pub(super) fn scan_granule_spans(
    rel: &HostRel,
    s: &HostF2Scan,
    f: &CSiftF2Rel,
    part: &CSiftPart,
    spans: &mut CSiftF2Spans,
) -> Result<c_int, SiftError> {
    let spans_ptr = from_mut(spans);
    unsafe {
        pg_try(move || {
            let info = CScanPgInfo::load(s);
            let cur_cx = crate::f2::storage::col_delta::sift_cd_pg_mcxt_op(0, ptr::null_mut());
            crate::f2::storage::part::prune::sift_f2_granule_spans(
                rel.as_ptr(),
                part,
                from_ref(f).cast(),
                info.keys_ptr.cast(),
                info.keyplan_ptr.cast(),
                spans_ptr.cast(),
                cur_cx,
            )
        })
    }
}
pub(super) fn scan_prefetch_spans(
    rel: &HostRel,
    part: &CSiftPart,
    gdir: Option<&CGranuleDesc>,
    items: &[[u32; 2]],
) -> Result<(), SiftError> {
    let gdir_ptr = opt_ptr(gdir);
    unsafe {
        pg_try(move || {
            let _ = host::sift_f2_prefetch_spans(
                rel,
                from_ref(part).cast(),
                gdir_ptr,
                items.as_ptr().cast(),
                items.len() as c_int,
            );
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub(super) fn scan_pinned_frontier(
    rel: &HostRel,
    s: &HostF2Scan,
    schema: &CSiftColSchema,
    pin: &mut CSiftF2PartPin,
    pp: &CPartPreds,
    spans: &CSiftF2Spans,
    nspans: c_int,
    px: Option<&HostPendingIndex>,
    snap: Option<&HostSnap>,
) -> Result<(), SiftError> {
    let (pin_ptr, px_ptr, snap_ptr) = (from_mut(pin), opt_px(px), opt_snap(snap));
    unsafe {
        pg_try(move || {
            host::sift_f2_scan_pinned_frontier(
                rel.as_ptr(),
                s.as_ptr(),
                from_ref(schema).cast(),
                pin_ptr.cast(),
                from_ref(pp).cast(),
                from_ref(spans).cast(),
                nspans,
                px_ptr,
                snap_ptr,
            );
        })
    }
}
/// The rows of the slab of a partition with the columns of `cols`.
pub(super) fn scan_slab_rows<'a>(
    rel: &HostRel,
    f: &'a CSiftF2Rel,
    e: &CSiftPartitionEntry,
    l0_head: u32,
    snap: Option<&HostSnap>,
    cols: Option<&[bool]>,
) -> Result<LentRows<'a, Rows>, SiftError> {
    let mut rows = new_rows(&f.spec)?;
    let snap_ptr = opt_snap(snap);
    // SAFETY: the scan has the relation, the entry and the snapshot open.
    unsafe {
        let head = if l0_head == PG_INVALID_BLOCK { pg_try(|| part_l0_head(rel.as_ptr(), e))? } else { l0_head };
        read_slab(rel, e.part_id, head, &f.spec, snap_ptr, &Pick { tid: None, cols }, Some(&mut rows))?;
    }
    lend(rows, &f.spec)
}
pub(super) fn scan_slab_bridge(s: &HostF2Scan, tids: &[u64]) -> Result<*mut u64, SiftError> {
    // SAFETY: the scan is open.
    unsafe { pg_try(|| host::sift_f2_scan_slab_bridge(s.as_ptr(), tids.as_ptr(), tids.len() as i32).cast()) }
}
pub(super) fn scan_hydrate_tails(
    rel: &HostRel,
    s: &HostF2Scan,
    plan: &CPlanSnapshotPrefix,
) -> Result<(*const CPlanSnapshotPrefix, *const crate::f2::storage::abi::structs::CSiftPartTailView), SiftError> {
    let mut plan_ptr: *const CPlanSnapshotPrefix = plan;
    let plan_pp = &raw mut plan_ptr;
    let tails = unsafe {
        pg_try(move || {
            crate::f2::manifest::mf::rt_tail::sift_plan_hydrate_tails(rel, plan_pp.cast(), CScanPgInfo::load(s).cx)
                .cast_const()
                .cast()
        })?
    };
    Ok((plan_ptr, tails))
}
pub(super) fn scan_unique_lookup<'a>(
    s: &'a HostF2Scan,
    scan: &HostIndexScan,
) -> Result<Option<UniqLookup<'a>>, SiftError> {
    unsafe {
        use sift_pg_base::pg::McxtOps as _;
        let mop = scan_meta_load(s, scan);
        let found = unique_lookup(scan, sift_pg_base::pg::McxtRef::from_raw(CScanPgInfo::load(s).cx))?;
        if found.is_none() && stage_exports::sift_stage_has_pending(mop.rel) {
            stage_exports::sift_r3_stage_flush(mop.rel)?;
        }
        Ok(found)
    }
}
pub(super) fn scan_plan_hydrated_get_matching(
    rel: &HostRel,
    s: &HostF2Scan,
) -> Result<*const CPlanSnapshotPrefix, SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::manifest::mf::rt_tail::sift_plan_hydrated_get_matching(
                rel.as_ptr(),
                CScanPgInfo::load(s).cx,
                Some(scan_part_match_cb),
                s.as_ptr(),
            )
            .cast()
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub(super) fn scan_emit_batch(
    s: &HostF2Scan,
    views: &mut [CColView],
    tid: Option<&[u64]>,
    live: &[u64],
    maybe: &[u64],
    dctx: &mut super::sparse_gran::F2DeferredLoadCtx,
    n: c_int,
    has_cdi: bool,
) -> Result<(), SiftError> {
    let (views_ptr, tid_ptr, dctx_ptr) = (views.as_mut_ptr(), tid.map_or(ptr::null(), <[u64]>::as_ptr), from_mut(dctx));
    unsafe {
        pg_try(move || {
            let info = CScanPgInfo::load(s);
            let batch = CScanBatchView {
                views: views_ptr,
                tid: tid_ptr,
                live: live.as_ptr(),
                scores: info.bscores,
                maybe: maybe.as_ptr(),
                part: info.part,
                n,
                batch_flags: if has_cdi { super::types::SIFT_BATCH_HAS_COL_DELTA } else { 0 },
                deferred: if info.flag(super::types::FLG_SINK_DEFERRED) {
                    super::types::DeferredLoadTail {
                        load_leaves: Some(super::sparse_run::sift_rs_scan_deferred_load_leaves),
                        load_elems: Some(sift_f2_deferred_load_elems),
                        leaf_zone: Some(sift_f2_deferred_leaf_zone),
                        load_ctx: dctx_ptr.cast(),
                    }
                } else {
                    super::types::DeferredLoadTail::default()
                },
            };
            host::sift_f2_call_sink(s.as_ptr(), (&raw const batch).cast());
        })
    }
}
pub(super) fn scan_stride_mask(
    rel: &HostRel,
    part: &CSiftPart,
    pp: &CPartPreds,
    g: u32,
    nrows: c_int,
    active: &mut [u64],
) -> Result<(), SiftError> {
    let act_ptr = active.as_mut_ptr();
    unsafe {
        pg_try(move || host::sift_f2_scan_stride_mask(rel.as_ptr(), part, from_ref(pp).cast(), g, nrows, act_ptr))
    }
}
#[allow(clippy::too_many_arguments)]
pub(super) fn scan_bridge_probe_and_filter(
    rel: &HostRel,
    s: &HostF2Scan,
    cd_map: Option<&CSiftColDeltaPartMap>,
    pp: &CPartPreds,
    g: u32,
    lg: &mut CSiftLazyGranule,
    gv: &mut CGranuleView,
    dg: Option<&CDvGran>,
    px: Option<&HostPendingIndex>,
    pend_hit: bool,
    snap: Option<&HostSnap>,
    active: &mut [u64],
    dead: &mut [u64],
    exceptions: &[bool],
    decided: &mut [bool],
) -> Result<(*mut u64, bool, bool, u32), SiftError> {
    let (lg_ptr, gv_ptr, cd_ptr, dg_ptr, px_ptr, snap_ptr) =
        (from_mut(lg), from_mut(gv), opt_ptr(cd_map), opt_ptr(dg), opt_px(px), opt_snap(snap));
    let (act_ptr, dead_ptr, exc_ptr, dec_ptr) =
        (active.as_mut_ptr(), dead.as_mut_ptr(), exceptions.as_ptr(), decided.as_mut_ptr());
    unsafe {
        let (mut tids_io, mut any_dead, mut dv_done) = (ptr::null_mut::<u64>(), false, false);
        let n = sift_pg_base::pg::pg_try_call(|| {
            host::sift_f2_scan_bridge_probe(
                rel.as_ptr(),
                s.as_ptr(),
                cd_ptr,
                g,
                lg_ptr.cast(),
                gv_ptr.cast(),
                dg_ptr,
                px_ptr,
                pend_hit,
                snap_ptr,
                act_ptr,
                &mut tids_io,
                dead_ptr,
                &mut any_dead,
                &mut dv_done,
            )
        })??;
        let live = if n != 0 {
            pg_try(move || {
                sift_f2_filter_chunks(
                    rel.as_ptr(),
                    s.as_ptr(),
                    g,
                    lg_ptr.cast(),
                    gv_ptr.cast(),
                    from_ref(pp).cast(),
                    exc_ptr,
                    dec_ptr,
                    act_ptr,
                )
            })?
        } else {
            0
        };
        Ok((tids_io, any_dead, dv_done, live))
    }
}
pub(super) use super::op_dispatch::{
    scan_call_gran_sink, scan_cdi_patch_granule, scan_prune_preload_zones, scan_read_part_dv,
    scan_sparse_preload_zones, scan_zones_exclude_part, scan_zones_filter_batch,
};
