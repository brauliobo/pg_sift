use super::op_dispatch::*;
use super::types::{CConjunctInit, CPartPreds, CScanOp, CScanPgInfo, CSiftCfiltPred};
use crate::f2::storage::compact::runner::pg_try::pg_try;
use crate::f2::storage::l0::ops::slab::read_slab;
use crate::f2::storage::l0::ops::stage_exports;
use crate::f2::storage::l0::rows::{LentRows, lend};
use crate::f2::storage::l0::uniq::probe::{UniqLookup, unique_lookup};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_f2_l0::rows::Rows;
use sift_f2_l0::rows::batch::Pick;
use sift_host::SiftError;
use sift_pg_table::rows::new_rows;
pub(super) fn scan_read_nonnull_rows(
    rel: &sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    gdesc: *const CGranuleDesc,
    col: c_int,
    out: *mut u16,
    cap: u16,
) -> Result<c_int, SiftError> {
    unsafe {
        pg_try(move || c_int::from(sift_part_read_nonnull_rows(rel.as_ptr(), part.cast(), gdesc.cast(), col, out, cap)))
    }
}
pub(super) fn scan_skip_open(
    rel: &sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
) -> Result<*mut crate::f2::storage::part::skip_probe::CSkipReader, SiftError> {
    unsafe { pg_try(move || crate::f2::storage::root::trampolines::sift_skip_open(rel.as_ptr(), part)) }
}
pub(super) fn scan_skip_query(
    s: &sift_abi::HostF2Scan,
    schema: *const sift_pg_table::types::CSiftColSchema,
    col: c_int,
    pred_idx: usize,
    skip: *mut crate::f2::storage::part::skip_probe::CSkipReader,
    pred: *const sift_pg_col::host::types::CColPred,
    cf: *const super::types::CSiftCfiltPred,
) -> Result<*mut crate::f2::storage::part::skip_probe::CSkipQuery, SiftError> {
    unsafe {
        pg_try(move || {
            let info = CScanPgInfo::load(s.as_ptr());
            let col_def = crate::f2::storage::abi::ColSchemaRef::from_ptr(schema)
                .and_then(|sv| sv.col_ptr(col as usize))
                .unwrap_or(ptr::null());
            let pset = info.psets.byte_add(pred_idx * 88);
            crate::f2::storage::root::trampolines::sift_skip_query(
                skip,
                col_def.cast(),
                pred.cast(),
                (*cf).part.cast(),
                pset.cast(),
            )
        })
    }
}
pub(super) fn scan_skip_probe_kind(
    rel: &sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    skip: *mut crate::f2::storage::part::skip_probe::CSkipReader,
    sq: *mut crate::f2::storage::part::skip_probe::CSkipQuery,
    g: u32,
    no_nulls: bool,
) -> Result<(c_int, c_int), SiftError> {
    unsafe {
        pg_try(move || {
            let mut kind: c_int = 0;
            let verdict = crate::f2::storage::root::trampolines::sift_skip_probe_kind(
                rel, part, skip, sq, g, no_nulls, &mut kind,
            );
            (verdict, kind)
        })
    }
}
pub(super) fn scan_lazy_granule_load(
    rel: &sift_abi::HostRel,
    lg: *mut super::types::CSiftLazyGranule,
    chunks: &[c_int],
) -> Result<u64, SiftError> {
    let ptr = chunks.as_ptr();
    let len = chunks.len() as c_int;
    unsafe { pg_try(move || sift_lazy_granule_load(rel.as_ptr(), lg.cast(), ptr, len)) }
}
pub(super) fn scan_granule_open_part(
    rel: &sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    lg: *const super::types::CSiftLazyGranule,
) -> Result<CSiftGranuleView, SiftError> {
    unsafe {
        pg_try(move || sift_granule_open_part(rel.as_ptr(), part, (*lg).rec, (*lg).gd.data_len, &raw const (*lg).gd))
    }
}
pub(super) fn scan_cfstr_memo_open(cx: *mut sift_abi::HostMemCtx) -> Result<(), SiftError> {
    // SAFETY: `sift_cfstr_memo_open` uses `MCXT_ALLOC_NO_OOM` and cannot longjmp.
    if unsafe { sift_cfstr_memo_open(cx) } { Ok(()) } else { Err(SiftError::oom("out of memory", String::new())) }
}
pub(super) fn scan_call_sink<T>(s: &sift_abi::HostF2Scan, batch: *mut T) -> Result<(), SiftError> {
    unsafe { pg_try(move || crate::host::sift_f2_call_sink(s.as_ptr(), batch.cast())) }
}
pub(super) fn scan_dv_mask64<T>(
    dg: *const T,
    snap: *mut sift_abi::HostSnap,
    dead: &mut [u64],
) -> Result<bool, SiftError> {
    let dst = dead.as_mut_ptr();
    unsafe { pg_try(move || crate::f2::storage::l0::delvec::api::sift_dv_mask64(dg.cast(), snap, dst) != 0) }
}
pub(super) fn scan_lazy_granule_open_desc(
    rel: &sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    g: u32,
    gd: *const CGranuleDesc,
    lg: *mut super::types::CSiftLazyGranule,
) -> Result<(), SiftError> {
    unsafe { pg_try(move || sift_lazy_granule_open_desc(rel.as_ptr(), part, g, gd, lg.cast())) }
}
pub(super) fn scan_pin_zones(
    rel: &sift_abi::HostRel,
    pin: *mut crate::f2::storage::abi::structs::CSiftF2PartPin,
    col: c_int,
) -> Result<*const crate::f2::storage::l0::zone_verdict::SiftZone, SiftError> {
    unsafe {
        pg_try(move || crate::f2::storage::root::trampolines::sift_f2_pin_zones(rel.as_ptr(), pin.cast(), col).cast())
    }
}
pub(super) fn scan_pin_tidx(
    rel: &sift_abi::HostRel,
    pin: *mut crate::f2::storage::abi::structs::CSiftF2PartPin,
) -> Result<*const c_void, SiftError> {
    unsafe { pg_try(move || crate::f2::storage::l0::gbuf::gbuf::sift_f2_pin_tidx(rel.as_ptr(), pin.cast()).cast()) }
}
pub(super) fn scan_pin_dv_granule(
    rel: &sift_abi::HostRel,
    pin: *mut crate::f2::storage::abi::structs::CSiftF2PartPin,
    g: u32,
) -> Result<*const c_void, SiftError> {
    unsafe {
        pg_try(move || crate::f2::storage::l0::gbuf::dv::sift_f2_pin_dv_granule(rel.as_ptr(), pin.cast(), g).cast())
    }
}
pub(super) fn scan_zones_exclude(
    rel: &sift_abi::HostRel,
    s: &sift_abi::HostF2Scan,
    schema: *const sift_pg_table::types::CSiftColSchema,
    pin: *mut crate::f2::storage::abi::structs::CSiftF2PartPin,
    g: u32,
    nrows: u32,
    exc: *const crate::f2::storage::abi::base::CVariantExcSummary,
    nexc: c_int,
) -> Result<bool, SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            crate::host::sift_f2_zones_exclude(
                rel.as_ptr(),
                s.as_ptr(),
                schema.cast(),
                pin.cast(),
                g,
                nrows,
                crate::host::input_ptr(exc),
                nexc,
            )
        })?
    }
}
pub(super) fn scan_dyn_prune_granule(
    rel: &sift_abi::HostRel,
    s: &sift_abi::HostF2Scan,
    schema: *const sift_pg_table::types::CSiftColSchema,
    pin: *mut crate::f2::storage::abi::structs::CSiftF2PartPin,
    g: u32,
    gm: *const c_void,
) -> Result<c_int, SiftError> {
    unsafe {
        pg_try(move || {
            let info = CScanPgInfo::load(s.as_ptr());
            crate::f2::storage::store::scan_rows::sift_f2_dyn_prune_granule(
                rel,
                schema,
                pin,
                info.dyn_preds.cast(),
                info.ndyn_preds,
                g,
                gm.cast(),
                false,
            )
        })
    }
}
pub(super) fn scan_call_part_sink(
    s: &sift_abi::HostF2Scan,
    desc: *const crate::f2::storage::abi::structs::CSiftPartDesc,
    clean: bool,
) -> Result<bool, SiftError> {
    unsafe {
        pg_try(move || {
            let info = CScanPgInfo::load(s.as_ptr());
            let mut tids_unneeded = info.flag(FLG_TIDS_UNNEEDED);
            let r = sift_f2_call_part_sink(s.as_ptr(), desc.cast(), clean, &mut tids_unneeded);
            sift_scan_pg_set(s.as_ptr(), 1, usize::from(tids_unneeded));
            r
        })
    }
}
pub(super) fn scan_point(
    rel: &sift_abi::HostRel,
    s: &sift_abi::HostF2Scan,
    schema: *const sift_pg_table::types::CSiftColSchema,
    pin: *mut crate::f2::storage::abi::structs::CSiftF2PartPin,
    patched: bool,
    pc: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    unsafe { pg_try(move || sift_f2_scan_point(rel.as_ptr(), s.as_ptr(), schema.cast(), pin.cast(), patched, pc)) }
}
pub(super) fn scan_pin_hold(
    rel: &sift_abi::HostRel,
    desc: *const crate::f2::storage::abi::structs::CSiftPartDesc,
    part_id: u32,
) -> Result<*mut crate::f2::storage::abi::structs::CSiftF2PartPin, SiftError> {
    unsafe {
        pg_try(move || {
            let pin = crate::f2::storage::root::trampolines::sift_f2_scan_pin(rel.as_ptr(), desc.cast(), part_id);
            sift_f2_pin_hold(pin.cast()).cast()
        })
    }
}
pub(super) fn scan_maint_note_part(
    rel: &sift_abi::HostRel,
    e: *const crate::f2::storage::abi::structs::CSiftPartitionEntry,
) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::storage::compact::runner::vac::maint_api::sift_f2_maint_note_parts(rel.as_ptr(), e, 1, false);
        })
    }
}
pub(super) fn scan_pending_index_head(
    rel: &sift_abi::HostRel,
    part_id: u64,
    pd_head: u32,
    snap: *mut sift_abi::HostSnap,
    staged_px: *const sift_abi::HostPendingIndex,
) -> Result<*mut sift_abi::HostPendingIndex, SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::storage::root::entry::sift_f2_pending_index_head(rel.as_ptr(), part_id, pd_head, snap, staged_px)
                .cast()
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub(super) fn scan_decode_view(
    schema: *const sift_pg_table::types::CSiftColSchema,
    gv: *const crate::f2::storage::abi::granule::CGranuleView,
    views: *mut crate::f2::storage::abi::structs::CColView,
    leaf: c_int,
    n: c_int,
    want_dict: bool,
    want_payloads: bool,
    rows: *const u16,
    nrows: c_int,
) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            let vslot = views.add(leaf as usize);
            if (*vslot).isnull.is_null() {
                let col_def = crate::f2::storage::abi::ColSchemaRef::from_ptr(schema)
                    .and_then(|sv| sv.col_ptr(leaf as usize))
                    .unwrap_or(ptr::null());
                *vslot = crate::f2::storage::root::view::sift_f2_decode_view(
                    col_def.cast(),
                    gv.cast_mut(),
                    leaf,
                    n,
                    want_dict,
                    rows,
                    nrows,
                );
            }
            if want_payloads {
                crate::f2::storage::root::view::sift_f2_decode_payloads(gv.cast_mut(), leaf, vslot);
            }
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub(super) fn scan_decode_views(
    s: &sift_abi::HostF2Scan,
    schema: *const sift_pg_table::types::CSiftColSchema,
    gv: *const crate::f2::storage::abi::granule::CGranuleView,
    decided: Option<*const bool>,
    n: c_int,
    rows: *const u16,
    nrows: c_int,
    views: *mut crate::f2::storage::abi::structs::CColView,
) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            if let Some(dec) = decided {
                crate::host::sift_f2_scan_decode_pred_views(
                    s.as_ptr(),
                    schema.cast(),
                    gv.cast(),
                    dec,
                    n,
                    rows,
                    nrows,
                    views.cast(),
                )
            } else {
                crate::host::sift_f2_scan_decode_payload_views(
                    s.as_ptr(),
                    schema.cast(),
                    gv.cast(),
                    n,
                    rows,
                    nrows,
                    views.cast(),
                )
            }
        })?
    }
}
pub(super) fn scan_granule_tids_head(
    gv: *const crate::f2::storage::abi::granule::CGranuleView,
    n: c_int,
    out: *mut u64,
) -> Result<(), SiftError> {
    unsafe { pg_try(move || sift_granule_tids_head(gv.cast(), n, out)) }
}
pub(super) fn scan_sink_verdict(
    s: &sift_abi::HostF2Scan,
    verdict: c_int,
    live: *mut u64,
    maybe: *mut u64,
    r: c_int,
) -> Result<(), SiftError> {
    sift_pg_base::guard::call_host(|eb| unsafe { sift_f2_sink_verdict(s.as_ptr(), verdict, live, maybe, r, eb) })
}
pub(super) fn scan_part_open_desc(
    rel: &sift_abi::HostRel,
    desc: *const crate::f2::storage::abi::structs::CSiftPartDesc,
    part_id: u32,
) -> Result<*mut sift_pg_col::host::types::CSiftPart, SiftError> {
    unsafe {
        pg_try(move || crate::f2::storage::part::base::api::sift_part_open_desc(rel.as_ptr(), desc.cast(), part_id))
    }
}
pub(super) fn scan_part_read_gdesc(
    rel: &sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    g: u32,
) -> Result<CGranuleDesc, SiftError> {
    unsafe { pg_try(move || sift_part_read_gdesc(rel.as_ptr(), part, g)) }
}
pub(super) fn scan_pin_is_cached(
    rel: &sift_abi::HostRel,
    desc: *const crate::f2::storage::abi::structs::CSiftPartDesc,
) -> Result<bool, SiftError> {
    unsafe {
        pg_try(move || {
            let st = crate::f2::storage::store::sift_f2_store_open(rel.as_ptr());
            crate::f2::storage::l0::gbuf::pin_cache::sift_f2_pin_is_cached(rel, st, desc.cast())
        })
    }
}
pub(super) fn scan_seed_filter(
    rel: &sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    desc: *const crate::f2::storage::abi::structs::CSiftPartDesc,
    s: &sift_abi::HostF2Scan,
) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            let info = CScanPgInfo::load(s.as_ptr());
            crate::f2::storage::part::marks::sift_f2_seed_filter(
                rel,
                part,
                desc.cast(),
                info.preds,
                info.npreds,
                info.lf_ptr,
            );
        })
    }
}
pub(super) fn scan_point_cands_verify(
    s: &sift_abi::HostF2Scan,
    gv: *const crate::f2::storage::abi::granule::CGranuleView,
    cand: *mut u16,
    ncand: c_int,
) -> Result<(c_int, c_int), SiftError> {
    unsafe {
        pg_try(move || {
            let info = CScanPgInfo::load(s.as_ptr());
            let n = crate::f2::storage::part::point_dir::candidates::sift_point_cands_verify(
                info.cands.cast(),
                gv.cast(),
                cand,
                ncand,
            );
            (n, (*info.cands).pred_idx)
        })
    }
}
pub(super) fn scan_dict_pred_load(
    rel: &sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    col: c_int,
    cf: *mut CSiftCfiltPred,
    pred: *const sift_pg_col::host::types::CColPred,
    is_fsst: bool,
) -> Result<(bool, u64), SiftError> {
    unsafe {
        pg_try(move || {
            let kind = if is_fsst { SIFT_DICT_KIND_FSST } else { SIFT_DICT_KIND_STR };
            let dict = sift_part_dict_load(rel.as_ptr(), part, col, kind as i32);
            let cf = &mut *cf;
            let loaded = !dict.is_null();
            let mut count = 0u64;
            if loaded && !is_fsst {
                let dc = sift_dict_pred_prepare(pred.cast(), (*dict).n, (*dict).off, (*dict).bytes);
                cf.part = dc.cast();
                let dcr = &*dc.cast::<CSiftDictPredCache>();
                count = u64::from(dcr.n_matches) + u64::from(dcr.n_maybe);
            } else if loaded {
                cf.fsst_part = sift_fsst_pred_prepare((*dict).fsst, pred.cast());
            }
            (loaded, count)
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub(super) fn scan_exc_blocks_pred(
    rel: &sift_abi::HostRel,
    pin: *mut crate::f2::storage::abi::structs::CSiftF2PartPin,
    part: *const sift_pg_col::host::types::CSiftPart,
    schema: *const sift_pg_table::types::CSiftColSchema,
    col: c_int,
    pred: *const sift_pg_col::host::types::CColPred,
    exc: *const crate::f2::storage::abi::base::CVariantExcSummary,
    nexc: c_int,
    g: u32,
    part_level: bool,
) -> Result<bool, SiftError> {
    unsafe {
        pg_try(move || {
            let col_def = crate::f2::storage::abi::ColSchemaRef::from_ptr(schema)
                .and_then(|sv| sv.col_ptr(col as usize))
                .unwrap_or(ptr::null());
            if part_level {
                crate::f2::storage::root::trampolines::sift_f2_exc_blocks_part_pred(
                    rel, part, col_def, pred, exc, nexc, col,
                )
            } else {
                crate::f2::storage::part::pin_scan::sift_f2_exc_blocks_pred(
                    crate::f2::storage::part::pin_scan::SiftF2ExcBlocksPredArgs {
                        rel: rel.as_ptr(),
                        pin: pin.cast(),
                        part,
                        def: col_def,
                        pred,
                        ex: exc,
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
    rel: &sift_abi::HostRel,
    s: &sift_abi::HostF2Scan,
    pin: *mut crate::f2::storage::abi::structs::CSiftF2PartPin,
    pp: *const CPartPreds,
    schema: *const sift_pg_table::types::CSiftColSchema,
    g0: u32,
    snap: *mut sift_abi::HostSnap,
    px: *const sift_abi::HostPendingIndex,
    zones: *const *const crate::f2::storage::l0::zone_verdict::SiftZone,
    bound_zones: *const crate::f2::storage::l0::zone_verdict::SiftZone,
    win: *mut super::types::CGranuleWindow,
    tix: *const c_void,
    offer_zones: *mut *const crate::f2::storage::l0::zone_verdict::SiftZone,
    offer_exc: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            sift_f2_prefetch_window(
                rel.as_ptr(),
                s.as_ptr(),
                pin.cast(),
                pp.cast(),
                schema.cast(),
                (*pin).gdir,
                zones.cast(),
                bound_zones.cast(),
                g0,
                win.cast(),
                tix,
                snap,
                offer_zones.cast(),
                offer_exc,
                px,
            );
        })
    }
}
pub(super) fn scan_afilt_init(
    s: &sift_abi::HostF2Scan,
    init: &mut [CConjunctInit],
    reset: bool,
) -> Result<(), SiftError> {
    let init_ptr = init.as_mut_ptr();
    unsafe {
        pg_try(move || {
            let info = CScanPgInfo::load(s.as_ptr());
            let af = &mut *info.lf_ptr.cast::<crate::host::SiftAdaptiveFilter>();
            for (k, st) in sift_pg_base::guard::opt_slice(af.st, info.npreds.max(0) as usize).iter().enumerate() {
                let dst = &mut *init_ptr.add(k);
                dst.col = st.col;
                dst.barrier_group = st.barrier_group;
                dst.io_bytes_row = st.io;
                if !reset {
                    dst.pass_prior = st.pass;
                    dst.cpu_ns_row = st.cpu;
                }
            }
            if reset {
                crate::host::sift_afilt_reset(af, init_ptr.cast(), af.io_cold);
            }
        })
    }
}
pub(super) fn scan_stride_begin_and_seed(
    rel: &sift_abi::HostRel,
    s: &sift_abi::HostF2Scan,
    pin: *mut crate::f2::storage::abi::structs::CSiftF2PartPin,
    pp: *mut CPartPreds,
) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            sift_f2_scan_stride_begin(rel.as_ptr(), s.as_ptr(), pin.cast(), pp.cast());
            let info = CScanPgInfo::load(s.as_ptr());
            if !info.flag(super::types::FLG_AF_SEEN_ANY) {
                crate::f2::storage::part::marks::sift_f2_seed_filter(
                    rel,
                    (*pin).part,
                    (&raw const (*pin).desc).cast(),
                    info.preds,
                    info.npreds,
                    info.lf_ptr,
                );
            }
        })
    }
}
pub(super) fn scan_part_dicts_answer(
    rel: &sift_abi::HostRel,
    s: &sift_abi::HostF2Scan,
    e: *const crate::f2::storage::abi::structs::CSiftPartitionEntry,
    has_cd: bool,
    pin: *mut crate::f2::storage::abi::structs::CSiftF2PartPin,
    px: *const sift_abi::HostPendingIndex,
) -> Result<bool, SiftError> {
    unsafe { pg_try(move || sift_f2_part_dicts_answer(rel.as_ptr(), s.as_ptr(), e.cast(), has_cd, pin.cast(), px)) }
}
pub(super) fn scan_zones_answer(
    rel: &sift_abi::HostRel,
    s: &sift_abi::HostF2Scan,
    pin: *mut crate::f2::storage::abi::structs::CSiftF2PartPin,
    e: *const crate::f2::storage::abi::structs::CSiftPartitionEntry,
    has_cd: bool,
    desc: *const crate::f2::storage::abi::structs::CSiftPartDesc,
    px: *const sift_abi::HostPendingIndex,
) -> Result<bool, SiftError> {
    unsafe {
        pg_try(move || sift_f2_zones_answer(rel.as_ptr(), s.as_ptr(), pin.cast(), e.cast(), has_cd, desc.cast(), px))
    }
}
pub(super) fn scan_granule_spans(
    rel: &sift_abi::HostRel,
    s: &sift_abi::HostF2Scan,
    f: *const CSiftF2Rel,
    pin: *mut crate::f2::storage::abi::structs::CSiftF2PartPin,
    spans: *mut CSiftF2Spans,
) -> Result<c_int, SiftError> {
    unsafe {
        pg_try(move || {
            let info = CScanPgInfo::load(s.as_ptr());
            let cur_cx = crate::f2::storage::col_delta::sift_cd_pg_mcxt_op(0, ptr::null_mut());
            crate::f2::storage::part::prune::sift_f2_granule_spans(
                rel.as_ptr(),
                (*pin).part,
                f.cast(),
                info.keys_ptr.cast(),
                info.keyplan_ptr.cast(),
                spans.cast(),
                cur_cx,
            )
        })
    }
}
pub(super) fn scan_prefetch_spans(
    rel: &sift_abi::HostRel,
    pin: *mut crate::f2::storage::abi::structs::CSiftF2PartPin,
    items: *const [u32; 2],
    n: c_int,
) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            let _ = crate::host::sift_f2_prefetch_spans(rel, (*pin).part.cast(), (*pin).gdir, items.cast(), n);
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub(super) fn scan_pinned_frontier(
    rel: &sift_abi::HostRel,
    s: &sift_abi::HostF2Scan,
    schema: *const sift_pg_table::types::CSiftColSchema,
    pin: *mut crate::f2::storage::abi::structs::CSiftF2PartPin,
    pp: *const CPartPreds,
    spans: *const CSiftF2Spans,
    nspans: c_int,
    px: *const sift_abi::HostPendingIndex,
    snap: *mut sift_abi::HostSnap,
) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            sift_f2_scan_pinned_frontier(
                rel.as_ptr(),
                s.as_ptr(),
                schema.cast(),
                pin.cast(),
                pp.cast(),
                spans.cast(),
                nspans,
                px,
                snap,
            );
        })
    }
}
/// The rows of the slab of a partition with the columns of `cols`.
pub(super) fn scan_slab_rows<'a>(
    rel: &sift_abi::HostRel,
    f: &'a CSiftF2Rel,
    e: *const crate::f2::storage::abi::structs::CSiftPartitionEntry,
    l0_head: u32,
    snap: *mut sift_abi::HostSnap,
    cols: Option<&[bool]>,
) -> Result<LentRows<'a, Rows>, SiftError> {
    let mut rows = new_rows(&f.spec)?;
    // SAFETY: the scan has the relation, the entry and the snapshot open.
    unsafe {
        let head = if l0_head == PG_INVALID_BLOCK { pg_try(|| part_l0_head(rel.as_ptr(), e))? } else { l0_head };
        read_slab(&*rel, (*e).part_id, head, &f.spec, snap, &Pick { tid: None, cols }, Some(&mut rows))?;
    }
    lend(rows, &f.spec)
}
pub(super) fn scan_slab_bridge(s: &sift_abi::HostF2Scan, tids: &[u64]) -> Result<*mut u64, SiftError> {
    // SAFETY: the scan is open.
    unsafe { pg_try(|| crate::host::sift_f2_scan_slab_bridge(s.as_ptr(), tids.as_ptr(), tids.len() as i32).cast()) }
}
#[allow(clippy::too_many_arguments)]
pub(super) fn scan_walk_units_frontier(
    rel: &sift_abi::HostRel,
    s: &sift_abi::HostF2Scan,
    plan: *const crate::f2::storage::col_delta::CPlanSnapshotPrefix,
    snap: *mut sift_abi::HostSnap,
    staged: *const u64,
    nstaged: c_int,
    fn_cb: *const c_void,
    arg: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            sift_f2_walk_units_frontier(
                rel.as_ptr(),
                s.as_ptr().cast(),
                plan.cast(),
                snap,
                staged,
                nstaged,
                fn_cb,
                arg,
            );
        })
    }
}
pub(super) fn scan_hydrate_tails(
    rel: &sift_abi::HostRel,
    s: &sift_abi::HostF2Scan,
    plan_ptr: *mut *const crate::f2::storage::col_delta::CPlanSnapshotPrefix,
) -> Result<*const crate::f2::storage::abi::structs::CSiftPartTailView, SiftError> {
    unsafe {
        pg_try(move || {
            let info = CScanPgInfo::load(s.as_ptr());
            crate::f2::manifest::mf::rt_tail::sift_plan_hydrate_tails(rel, plan_ptr.cast(), info.cx).cast_const().cast()
        })
    }
}
pub(super) fn scan_invoke_unit_cb(
    rel: &sift_abi::HostRel,
    s: &sift_abi::HostF2Scan,
    fn_cb: *const c_void,
    unit: *const super::types::CF2Unit,
    arg: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            let cb: unsafe extern "C" fn(
                *mut sift_abi::HostF2Scan,
                *mut sift_abi::HostRel,
                *const super::types::CF2Unit,
                *mut c_void,
            ) = *(&raw const fn_cb).cast();
            cb(s.as_ptr(), rel.as_ptr(), unit, arg);
        })
    }
}
pub(super) fn scan_unique_lookup<'a>(
    s: &'a sift_abi::HostF2Scan,
    scan: &sift_abi::HostIndexScan,
) -> Result<Option<UniqLookup<'a>>, SiftError> {
    unsafe {
        use sift_pg_base::pg::McxtOps as _;
        let mut mop = CScanOp { s: s.as_ptr(), p0: scan.as_ptr().cast(), ..Default::default() };
        sift_scan_pg_misc_cb_c(4, &mut mop);
        let found = unique_lookup(scan, sift_pg_base::pg::McxtRef::from_raw(CScanPgInfo::load(s.as_ptr()).cx))?;
        if found.is_none() && stage_exports::sift_stage_has_pending(mop.rel) {
            stage_exports::sift_r3_stage_flush(mop.rel)?;
        }
        Ok(found)
    }
}
pub(super) fn scan_plan_hydrated_get_matching(
    rel: &sift_abi::HostRel,
    s: &sift_abi::HostF2Scan,
) -> Result<*const crate::f2::storage::col_delta::CPlanSnapshotPrefix, SiftError> {
    unsafe {
        pg_try(move || {
            let info = CScanPgInfo::load(s.as_ptr());
            crate::f2::manifest::mf::rt_tail::sift_plan_hydrated_get_matching(
                rel.as_ptr(),
                info.cx,
                Some(scan_part_match_cb),
                s.as_ptr(),
            )
            .cast()
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub(super) fn scan_emit_batch(
    s: &sift_abi::HostF2Scan,
    views: *mut crate::f2::storage::abi::structs::CColView,
    tid: *const u64,
    live: *const u64,
    maybe: *const u64,
    dctx: *mut super::sparse_gran::F2DeferredLoadCtx,
    n: c_int,
    has_cdi: bool,
) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            let info = CScanPgInfo::load(s.as_ptr());
            let def = info.flag(super::types::FLG_SINK_DEFERRED);
            let batch = super::types::CScanBatchView {
                views,
                tid,
                live,
                scores: info.bscores,
                maybe,
                part: info.part,
                n,
                batch_flags: if has_cdi { super::types::SIFT_BATCH_HAS_COL_DELTA } else { 0 },
                deferred: if def {
                    super::types::DeferredLoadTail {
                        load_leaves: Some(super::sparse_run::sift_rs_scan_deferred_load_leaves),
                        load_elems: Some(sift_f2_deferred_load_elems),
                        leaf_zone: Some(sift_f2_deferred_leaf_zone),
                        load_ctx: dctx.cast(),
                    }
                } else {
                    super::types::DeferredLoadTail::default()
                },
            };
            crate::host::sift_f2_call_sink(s.as_ptr(), (&raw const batch).cast());
        })
    }
}
pub(super) fn scan_stride_mask(
    rel: &sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    pp: *const CPartPreds,
    g: u32,
    nrows: c_int,
    active: *mut u64,
) -> Result<(), SiftError> {
    unsafe { pg_try(move || sift_f2_scan_stride_mask(rel.as_ptr(), part, pp.cast(), g, nrows, active)) }
}
#[allow(clippy::too_many_arguments)]
pub(super) fn scan_bridge_probe_and_filter(
    rel: &sift_abi::HostRel,
    s: &sift_abi::HostF2Scan,
    pp: *const CPartPreds,
    g: u32,
    lg: *mut super::types::CSiftLazyGranule,
    gv: *mut crate::f2::storage::abi::granule::CGranuleView,
    dg: *const c_void,
    px: *const sift_abi::HostPendingIndex,
    pend_hit: bool,
    snap: *mut sift_abi::HostSnap,
    active: *mut u64,
    dead: *mut u64,
    exceptions: *const bool,
    decided: *mut bool,
) -> Result<(*mut u64, bool, bool, u32), SiftError> {
    unsafe {
        let mut tids_io = ptr::null_mut::<u64>();
        let mut any_dead = false;
        let mut dv_done = false;
        let n = sift_pg_base::pg::pg_try_call(|| {
            crate::host::sift_f2_scan_bridge_probe(
                rel.as_ptr(),
                s.as_ptr(),
                (*pp).cd_map,
                g,
                lg.cast(),
                gv.cast(),
                dg,
                px,
                pend_hit,
                snap,
                active,
                &mut tids_io,
                dead,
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
                    lg.cast(),
                    gv.cast(),
                    pp.cast(),
                    exceptions,
                    decided,
                    active,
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
