use super::op_dispatch::*;
use super::types::{CPartPreds, CScanBatchView, CScanPgInfo, CSiftCfiltPred, CSiftLazyGranule};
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
use core::ffi::c_int;
use core::ptr::{self, from_mut, from_ref};
use sift_abi::{HostF2Scan, HostIndexScan, HostPendingIndex, HostRel, HostSnap};
use sift_f2_l0::rows::Rows;
use sift_f2_l0::rows::batch::Pick;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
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
    {
        crate::storage::part::skip_probe::open_skip_reader(rel, part)
            .map(|skip| skip.map_or(ptr::null_mut(), |reader| reader.into_raw()))
    }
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
            let col_def = ColSchemaRef::from_ref(schema).col(col as usize).map_or(ptr::null(), ptr::from_ref);
            let psets = opt_slice_mut(info.psets.cast::<crate::host::CSiftPredSet>(), info.npreds.max(0) as usize);
            trampolines::sift_skip_query(
                skip_ptr,
                col_def.cast(),
                from_ref(pred).cast(),
                dc_ptr,
                from_mut(&mut psets[pred_idx]).cast(),
            )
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
    crate::storage::part::skip_probe::probe_kind(rel, part, skip, sq, g, no_nulls)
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
    unsafe { pg_try(move || (crate::host::bindings().agg.sift_f2_call_sink)(s.as_ptr(), from_ref(batch).cast())) }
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
    unsafe {
        pg_try(move || {
            trampolines::sift_f2_pin_zones(rel, &*pin_ptr.cast(), col)
                .map_or(core::ptr::null(), |zones| zones.as_ptr())
                .cast()
        })
    }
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
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            (crate::host::bindings().agg.sift_f2_zones_exclude)(rel, s, &*from_ref(schema).cast(), pin, g, nrows, exc)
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
    let pin_ptr = from_mut(pin);
    pg_try(move || unsafe {
        let info = CScanPgInfo::load(s);
        crate::f2::storage::store::scan_rows::sift_f2_dyn_prune_granule(
            rel,
            Some(ColSchemaRef::from_ref(schema)),
            &mut *pin_ptr,
            opt_slice(info.dyn_preds.cast(), info.ndyn_preds.max(0) as usize),
            g,
            gm,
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
            let r = (crate::host::bindings().agg.sift_f2_call_part_sink)(s, desc_ptr, clean, &mut tids_unneeded);
            sift_scan_pg_set(s.as_ptr(), 1, usize::from(tids_unneeded));
            r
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
    let col_def = ColSchemaRef::from_ref(schema)
        .col(leaf as usize)
        .map(ptr::from_ref)
        .ok_or_else(|| SiftError::invariant("missing scan column definition"))?;
    unsafe {
        pg_try(move || {
            if (*vslot).isnull.is_null() {
                *vslot = crate::storage::root::view::decode_column(&*col_def.cast(), gv, leaf, n, want_dict, rows);
            }
            if want_payloads {
                crate::f2::storage::root::view::sift_f2_decode_payloads(gv, leaf, &mut *vslot);
            }
        })
    }
}
pub fn decoded_bytes(view: &CColView, n: c_int, rows: Option<&[u16]>) -> u64 {
    use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT};
    let count = rows.map_or(n.max(0) as u64, |r| r.len() as u64);
    if view.kind == SIFT_CELL_INT || view.kind == SIFT_CELL_F8 {
        return count * 9;
    }
    if !view.dcode.is_null() {
        return count * 5;
    }
    if view.slen.is_null() {
        return count;
    }
    let slens = unsafe { opt_slice(view.slen, n.max(0) as usize) };
    let bytes: u64 = match rows {
        Some(rs) => rs.iter().map(|&r| u64::from(slens[usize::from(r)])).sum(),
        None => slens.iter().map(|&len| u64::from(len)).sum(),
    };
    count * 5 + bytes
}

pub(super) fn scan_decode_views(
    info: &CScanPgInfo,
    schema: &CSiftColSchema,
    gv: &CGranuleView,
    decided: Option<&[bool]>,
    n: c_int,
    rows: Option<&[u16]>,
    views: &mut [CColView],
) -> Result<(), SiftError> {
    use super::types::{COL_CMP_KEY_EXISTS, FLG_HAS_SINK};
    use crate::storage::store::op_dispatch::pred_nleaves;
    unsafe {
        let cols = ColSchemaRef::from_ref(schema).cols();
        let mut decode = |leaf: c_int, dict: bool, payload: bool, key: bool| -> Result<(), SiftError> {
            let i = leaf as usize;
            let bytes = if key {
                if !views[i].keyp.is_null() {
                    return Ok(());
                }
                views[i].keyp = sift_pg_base::pg::pg_try_call(|| {
                    crate::storage::root::view::sift_f2_decode_keyp(gv, leaf, n).as_mut_ptr()
                })?;
                n.max(0) as u64
            } else {
                let load = views[i].isnull.is_null();
                let extra = payload && views[i].xpay.is_null() && scan_col_flags(schema, leaf, None).2;
                if !load && !extra {
                    return Ok(());
                }
                scan_decode_view(schema, gv, views, leaf, n, dict, extra, rows)?;
                if !load || info.grans.is_null() {
                    return Ok(());
                }
                decoded_bytes(&views[i], n, rows)
            };
            if let Some(stats) = info.grans.cast::<sift_pg_table::types::CSiftF2GranCounts>().as_mut() {
                stats.bytes_decoded += bytes;
            }
            Ok(())
        };
        if let Some(decided) = decided {
            for (k, pred) in info.predicates().iter().enumerate() {
                if !decided[k] {
                    for leaf in pred.col..pred.col + pred_nleaves(cols, pred) {
                        decode(leaf, false, false, pred.op == COL_CMP_KEY_EXISTS)?;
                    }
                }
            }
        } else {
            if !info.flag(FLG_HAS_SINK) {
                for &leaf in opt_slice(info.ret_leaf, info.nret.max(0) as usize) {
                    decode(leaf, false, false, false)?;
                }
            }
            let sink_dict = opt_slice(info.sink_dict, info.nsink_leaves.max(0) as usize);
            for (j, &leaf) in opt_slice(info.sink_leaves, info.nsink_leaves.max(0) as usize).iter().enumerate() {
                decode(leaf, sink_dict.get(j).copied().unwrap_or(false), true, false)?;
            }
        }
    }
    Ok(())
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
    let part = unsafe { sift_pg_col::host::types::OpenPart::borrow(part)? };
    crate::storage::granule::part::read::part_read_gdesc(rel, part.into(), g)
}
pub(super) fn scan_pin_is_cached(rel: &HostRel, desc: &CSiftPartDesc) -> Result<bool, SiftError> {
    unsafe {
        pg_try(move || {
            let st = crate::f2::storage::store::sift_f2_store_open(rel.as_ptr());
            crate::f2::storage::l0::gbuf::pin_cache::sift_f2_pin_is_cached(rel, st.as_ref(), &*from_ref(desc).cast())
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
            let order = info.order;
            crate::f2::storage::part::marks::sift_f2_seed_filter(
                rel,
                part,
                &*from_ref(desc).cast(),
                info.predicates(),
                &mut *order,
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
                &*info.cands.cast(),
                gv,
                opt_slice_mut(cand_ptr, ncand.max(0) as usize),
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
            let dict = sift_part_dict_load(rel, &*part, col, kind as i32);
            let cf = &mut *cf_ptr;
            let loaded = !dict.is_null();
            let mut count = 0u64;
            if loaded && !is_fsst {
                let dc = sift_dict_pred_prepare(from_ref(pred).cast(), (*dict).n, (*dict).off, (*dict).bytes);
                cf.part = dc.cast();
                let dcr = &*dc.cast::<CSiftDictPredCache>();
                count = u64::from(dcr.n_matches) + u64::from(dcr.n_maybe);
            } else if loaded {
                cf.fsst_part = sift_pg_col::gran::tramps::gran_result_out(None, ptr::null_mut(), |out| {
                    *out = core::ptr::from_mut(
                        crate::storage::granule::filter::fsst::fsst_pred_prepare_impl(
                            &*(*dict).fsst.cast(),
                            &*from_ref(pred).cast(),
                        )?
                        .leak()?,
                    )
                    .cast();
                    Ok(())
                });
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
            let col_def = ColSchemaRef::from_ref(schema).col(col as usize).map_or(ptr::null(), ptr::from_ref);
            if part_level {
                trampolines::sift_f2_exc_blocks_part_pred(rel, part, col_def.as_ref(), pred, exc, col)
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
pub(super) fn scan_stride_begin_and_seed(
    rel: &HostRel,
    s: &HostF2Scan,
    pin: &mut CSiftF2PartPin,
    part: &CSiftPart,
    desc: &CPartDesc,
    pp: &mut CPartPreds,
) -> Result<(), SiftError> {
    unsafe {
        (crate::host::bindings().agg.sift_f2_scan_stride_begin)(rel, s, pin, pp)?;
        pg_try(move || {
            let info = CScanPgInfo::load(s);
            if !info.flag(super::types::FLG_AF_SEEN_ANY) {
                let order = info.order;
                crate::f2::storage::part::marks::sift_f2_seed_filter(
                    rel,
                    part,
                    &*from_ref(desc).cast(),
                    info.predicates(),
                    &mut *order,
                );
            }
        })
    }
}
macro_rules! scan_part_answer_call {
    ($pin:expr, $px:expr, |$pin_ptr:ident, $px_ptr:ident| $call:expr) => {{
        let ($pin_ptr, $px_ptr) = (from_mut($pin), opt_px($px));
        unsafe { pg_try(move || $call) }
    }};
}

pub(super) fn scan_part_dicts_answer(
    rel: &HostRel,
    s: &HostF2Scan,
    e: &CSiftPartitionEntry,
    has_cd: bool,
    pin: &mut CSiftF2PartPin,
    px: Option<&HostPendingIndex>,
) -> Result<bool, SiftError> {
    scan_part_answer_call!(pin, px, |pin_ptr, px_ptr| (crate::host::bindings().agg.sift_f2_part_dicts_answer)(
        rel.as_ptr(),
        s.as_ptr(),
        from_ref(e).cast(),
        has_cd,
        pin_ptr.cast(),
        px_ptr,
    ))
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
    scan_part_answer_call!(pin, px, |pin_ptr, px_ptr| (crate::host::bindings().agg.sift_f2_zones_answer)(
        rel.as_ptr(),
        s.as_ptr(),
        pin_ptr.cast(),
        from_ref(e).cast(),
        has_cd,
        from_ref(desc).cast(),
        px_ptr,
    ))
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
            let cur_cx = sift_pg_base::pg::externs::CurrentMemoryContext;
            crate::f2::storage::part::prune::sift_f2_granule_spans(
                rel,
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
#[allow(clippy::too_many_arguments)]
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
    // SAFETY: the scan has the relation, the entry and the snapshot open.
    {
        let head = if l0_head == PG_INVALID_BLOCK { pg_try(|| part_l0_head(rel, e))? } else { l0_head };
        read_slab(rel, e.part_id, head, &f.spec, snap, &Pick { tid: None, cols }, Some(&mut rows))?;
    }
    lend(rows, &f.spec)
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
            crate::f2::manifest::mf::rt_tail::sift_plan_hydrate_tails(
                rel,
                &mut *plan_pp.cast(),
                <sift_pg_base::pg::McxtRef<'_> as sift_pg_base::pg::McxtOps>::from_raw(CScanPgInfo::load(s).cx),
            )
            .into_raw()
            .cast::<sift_pg_table::types::CSiftPartTailView>()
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
            stage_exports::sift_r3_stage_flush(sift_pg_base::pg::held(mop.rel))?;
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
            (crate::host::bindings().agg.sift_f2_call_sink)(s.as_ptr(), (&raw const batch).cast());
        })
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
            (crate::host::bindings().agg.sift_f2_scan_bridge_probe)(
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
            let np = (*CScanPgInfo::load(s).order).order().len();
            super::filters::filter_chunks(
                rel,
                s,
                &mut *lg,
                &*gv,
                &*pp,
                opt_slice(exc_ptr, np),
                opt_slice_mut(dec_ptr, np),
                opt_slice_mut(act_ptr, crate::f2::storage::abi::consts::SIFT_CFILT_WORDS),
            )?
        } else {
            0
        };
        Ok((tids_io, any_dead, dv_done, live))
    }
}
pub(super) use super::op_dispatch::{
    scan_call_gran_sink, scan_cdi_patch_granule, scan_prune_preload_zones, scan_read_part_dv,
    scan_sparse_preload_zones, scan_zones_exclude_part,
};
