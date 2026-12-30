use super::op_dispatch::*;
use super::types::{CScanOp, CScanPgInfo};
use crate::f2::storage::compact::runner::pg_try::pg_try;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_host::SiftError;
pub(super) fn scan_read_nonnull_rows(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    gdesc: *const CGranuleDesc,
    col: c_int,
    out: *mut u16,
    cap: u16,
) -> Result<c_int, SiftError> {
    unsafe {
        pg_try(move || c_int::from(sift_part_read_nonnull_rows(rel, part, gdesc, col, out, cap)))
    }
}
pub(super) fn scan_skip_open(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
) -> Result<*mut crate::f2::storage::part::skip_probe::CSkipReader, SiftError> {
    unsafe { pg_try(move || crate::f2::storage::root::trampolines::sift_skip_open(rel, part)) }
}
pub(super) fn scan_skip_query(
    s: *mut sift_abi::HostF2Scan,
    schema: *const sift_pg_table::types::CSiftColSchema,
    col: c_int,
    pred_idx: usize,
    skip: *mut crate::f2::storage::part::skip_probe::CSkipReader,
    pred: *const sift_pg_col::host::types::CColPred,
    cf: *const super::types::CSiftCfiltPred,
) -> Result<*mut crate::f2::storage::part::skip_probe::CSkipQuery, SiftError> {
    unsafe {
        pg_try(move || {
            let info = CScanPgInfo::load(s);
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
    rel: *mut sift_abi::HostRel,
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
    rel: *mut sift_abi::HostRel,
    lg: *mut super::types::CSiftLazyGranule,
    chunks: &[c_int],
) -> Result<u64, SiftError> {
    let ptr = chunks.as_ptr();
    let len = chunks.len() as c_int;
    unsafe { pg_try(move || sift_lazy_granule_load(rel, lg.cast(), ptr, len)) }
}
pub(super) fn scan_granule_open_part(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    lg: *const super::types::CSiftLazyGranule,
) -> Result<CSiftGranuleView, SiftError> {
    unsafe {
        pg_try(move || {
            sift_granule_open_part(rel, part, (*lg).rec, (*lg).gd.data_len, &raw const (*lg).gd)
        })
    }
}
pub(super) fn scan_cfstr_memo_open(cx: *mut sift_abi::HostMemCtx) -> Result<(), SiftError> {
    // SAFETY: `sift_cfstr_memo_open` uses `MCXT_ALLOC_NO_OOM` and cannot longjmp.
    if unsafe { sift_cfstr_memo_open(cx) } {
        Ok(())
    } else {
        Err(SiftError::oom("out of memory", String::new()))
    }
}
pub(super) fn scan_call_sink<T>(
    s: *mut sift_abi::HostF2Scan,
    batch: *mut T,
) -> Result<(), SiftError> {
    unsafe { pg_try(move || sift_f2_call_sink(s, batch.cast())) }
}
pub(super) fn scan_dv_mask64<T>(
    dg: *const T,
    snap: *mut sift_abi::HostSnap,
    dead: &mut [u64],
) -> Result<bool, SiftError> {
    let dst = dead.as_mut_ptr();
    unsafe {
        pg_try(move || {
            crate::f2::storage::l0::delvec::api::sift_dv_mask64(dg.cast(), snap, dst) != 0
        })
    }
}
pub(super) fn scan_lazy_granule_open_desc(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    g: u32,
    gd: *const CGranuleDesc,
    lg: *mut super::types::CSiftLazyGranule,
) -> Result<(), SiftError> {
    unsafe { pg_try(move || sift_lazy_granule_open_desc(rel, part, g, gd, lg.cast())) }
}
pub(super) fn scan_pin_zones(
    rel: *mut sift_abi::HostRel,
    pin: *mut crate::f2::storage::abi::structs::CSiftF2PartPin,
    col: c_int,
) -> Result<*const crate::f2::storage::l0::zone_verdict::SiftZone, SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::storage::root::trampolines::sift_f2_pin_zones(rel, pin.cast(), col).cast()
        })
    }
}
pub(super) fn scan_pin_tidx(
    rel: *mut sift_abi::HostRel,
    pin: *mut crate::f2::storage::abi::structs::CSiftF2PartPin,
) -> Result<*const c_void, SiftError> {
    unsafe {
        pg_try(move || crate::f2::storage::l0::gbuf::gbuf::sift_f2_pin_tidx(rel, pin.cast()).cast())
    }
}
pub(super) fn scan_pin_dv_granule(
    rel: *mut sift_abi::HostRel,
    pin: *mut crate::f2::storage::abi::structs::CSiftF2PartPin,
    g: u32,
) -> Result<*const c_void, SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::storage::l0::gbuf::dv::sift_f2_pin_dv_granule(rel, pin.cast(), g).cast()
        })
    }
}
pub(super) fn scan_zones_exclude(
    rel: *mut sift_abi::HostRel,
    s: *mut sift_abi::HostF2Scan,
    schema: *const sift_pg_table::types::CSiftColSchema,
    pin: *mut crate::f2::storage::abi::structs::CSiftF2PartPin,
    g: u32,
    nrows: u32,
    exc: *const crate::f2::storage::abi::base::CVariantExcSummary,
    nexc: c_int,
) -> Result<bool, SiftError> {
    unsafe {
        pg_try(move || {
            crate::host::sift_f2_zones_exclude(
                rel,
                s,
                schema.cast(),
                pin.cast(),
                g,
                nrows,
                exc.cast_mut().cast(),
                nexc,
            )
        })
    }
}
pub(super) fn scan_dyn_prune_granule(
    rel: *mut sift_abi::HostRel,
    s: *mut sift_abi::HostF2Scan,
    schema: *const sift_pg_table::types::CSiftColSchema,
    pin: *mut crate::f2::storage::abi::structs::CSiftF2PartPin,
    g: u32,
    gm: *const c_void,
) -> Result<c_int, SiftError> {
    unsafe {
        pg_try(move || {
            let info = CScanPgInfo::load(s);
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
    s: *mut sift_abi::HostF2Scan,
    desc: *const crate::f2::storage::abi::structs::CSiftPartDesc,
    clean: bool,
) -> Result<bool, SiftError> {
    unsafe {
        pg_try(move || {
            let info = CScanPgInfo::load(s);
            let mut tids_unneeded = info.flag(FLG_TIDS_UNNEEDED);
            let r = sift_f2_call_part_sink(s, desc.cast(), clean, &mut tids_unneeded);
            sift_scan_pg_set(s, 1, usize::from(tids_unneeded));
            r
        })
    }
}
pub(super) fn scan_point(
    rel: *mut sift_abi::HostRel,
    s: *mut sift_abi::HostF2Scan,
    schema: *const sift_pg_table::types::CSiftColSchema,
    pin: *mut crate::f2::storage::abi::structs::CSiftF2PartPin,
    patched: bool,
    pc: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    unsafe { pg_try(move || sift_f2_scan_point(rel, s, schema.cast(), pin.cast(), patched, pc)) }
}
pub(super) fn scan_pin_hold(
    rel: *mut sift_abi::HostRel,
    desc: *const crate::f2::storage::abi::structs::CSiftPartDesc,
    part_id: u32,
) -> Result<*mut crate::f2::storage::abi::structs::CSiftF2PartPin, SiftError> {
    unsafe {
        pg_try(move || {
            let pin =
                crate::f2::storage::root::trampolines::sift_f2_scan_pin(rel, desc.cast(), part_id);
            sift_f2_pin_hold(pin.cast()).cast()
        })
    }
}
pub(super) fn scan_maint_note_part(
    rel: *mut sift_abi::HostRel,
    e: *const crate::f2::storage::abi::structs::CSiftPartitionEntry,
) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::storage::compact::runner::vac::maint_api::sift_f2_maint_note_parts(
                rel, e, 1, false,
            );
        })
    }
}
pub(super) fn scan_pending_index_head(
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    pd_head: u32,
    snap: *mut sift_abi::HostSnap,
    staged_px: *const sift_abi::HostPendingIndex,
) -> Result<*mut sift_abi::HostPendingIndex, SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::storage::root::entry::sift_f2_pending_index_head(
                rel, part_id, pd_head, snap, staged_px,
            )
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
    s: *mut sift_abi::HostF2Scan,
    schema: *const sift_pg_table::types::CSiftColSchema,
    gv: *const crate::f2::storage::abi::granule::CGranuleView,
    decided: Option<*const bool>,
    n: c_int,
    rows: *const u16,
    nrows: c_int,
    views: *mut crate::f2::storage::abi::structs::CColView,
) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            if let Some(dec) = decided {
                crate::host::sift_f2_scan_decode_pred_views(
                    s,
                    schema.cast(),
                    gv.cast(),
                    dec,
                    n,
                    rows,
                    nrows,
                    views.cast(),
                );
            } else {
                crate::host::sift_f2_scan_decode_payload_views(
                    s,
                    schema.cast(),
                    gv.cast(),
                    n,
                    rows,
                    nrows,
                    views.cast(),
                );
            }
        })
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
    s: *mut sift_abi::HostF2Scan,
    verdict: c_int,
    live: *mut u64,
    maybe: *mut u64,
    r: c_int,
) -> Result<(), SiftError> {
    sift_pg_base::guard::call_host(|eb| unsafe {
        sift_f2_sink_verdict(s, verdict, live, maybe, r, eb)
    })
}
pub(super) fn scan_part_open_desc(
    rel: *mut sift_abi::HostRel,
    desc: *const crate::f2::storage::abi::structs::CSiftPartDesc,
    part_id: u32,
) -> Result<*mut sift_pg_col::host::types::CSiftPart, SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::storage::part::base::api::sift_part_open_desc(rel, desc.cast(), part_id)
        })
    }
}
pub(super) fn scan_part_read_gdesc(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    g: u32,
) -> Result<CGranuleDesc, SiftError> {
    unsafe { pg_try(move || sift_part_read_gdesc(rel, part, g)) }
}
pub(super) fn scan_pin_is_cached(
    rel: *mut sift_abi::HostRel,
    desc: *const crate::f2::storage::abi::structs::CSiftPartDesc,
) -> Result<bool, SiftError> {
    unsafe {
        pg_try(move || {
            let st = crate::f2::storage::store::sift_f2_store_open(rel);
            crate::f2::storage::l0::gbuf::pin_cache::sift_f2_pin_is_cached(rel, st, desc.cast())
        })
    }
}
pub(super) fn scan_seed_filter(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    desc: *const crate::f2::storage::abi::structs::CSiftPartDesc,
    s: *mut sift_abi::HostF2Scan,
) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            let info = CScanPgInfo::load(s);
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
    s: *mut sift_abi::HostF2Scan,
    gv: *const crate::f2::storage::abi::granule::CGranuleView,
    cand: *mut u16,
    ncand: c_int,
) -> Result<(c_int, c_int), SiftError> {
    unsafe {
        pg_try(move || {
            let info = CScanPgInfo::load(s);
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
pub(super) fn dispatch_scan_pg_op_rs(op: c_int, a: &mut CScanOp) -> Result<(), SiftError> {
    let ap: *mut CScanOp = a;
    unsafe {
        pg_try(move || {
            let a = &mut *ap;
            match op {
                4 => {
                    let kind = if a.b0 {
                        SIFT_DICT_KIND_FSST
                    } else {
                        SIFT_DICT_KIND_STR
                    };
                    let dict = sift_part_dict_load(a.rel, a.part, a.k, kind as i32);
                    let cf = &mut *a.p0.cast::<super::types::CSiftCfiltPred>();
                    a.b1 = !dict.is_null();
                    a.u0 = 0;
                    if !dict.is_null() && !a.b0 {
                        let dc = sift_dict_pred_prepare(
                            a.p1.cast(),
                            (*dict).n,
                            (*dict).off,
                            (*dict).bytes,
                        );
                        cf.part = dc.cast();
                        let dcr = &*dc.cast::<CSiftDictPredCache>();
                        a.u0 = u64::from(dcr.n_matches) + u64::from(dcr.n_maybe);
                    } else if !dict.is_null() {
                        cf.fsst_part = sift_fsst_pred_prepare((*dict).fsst, a.p1);
                    }
                }
                5 => {
                    let col_def = crate::f2::storage::abi::ColSchemaRef::from_ptr(a.schema)
                        .and_then(|sv| sv.col_ptr(a.k as usize))
                        .unwrap_or(ptr::null());
                    a.b0 = if a.b1 {
                        crate::f2::storage::root::trampolines::sift_f2_exc_blocks_part_pred(
                            a.rel,
                            a.part,
                            col_def,
                            a.p0.cast(),
                            a.p1.cast(),
                            a.n,
                            a.k,
                        )
                    } else {
                        crate::f2::storage::part::pin_scan::sift_f2_exc_blocks_pred(
                            crate::f2::storage::part::pin_scan::SiftF2ExcBlocksPredArgs {
                                rel: a.rel,
                                pin: a.pin.cast(),
                                part: a.part,
                                def: col_def,
                                pred: a.p0.cast(),
                                ex: a.p1.cast(),
                                nex: a.n,
                                g: a.g,
                                col: a.k,
                            },
                        )
                    };
                }
                15 => {
                    sift_f2_prefetch_window(
                        a.rel,
                        a.s,
                        a.pin.cast(),
                        a.pp.cast(),
                        a.schema.cast(),
                        (*a.pin).gdir,
                        a.p0.cast(),
                        a.p1,
                        a.g0,
                        a.p2,
                        a.p3,
                        a.snap,
                        a.p4.cast(),
                        a.p5.cast(),
                        a.px,
                    );
                }
                20 => {
                    let info = CScanPgInfo::load(a.s);
                    let af = &mut *info.lf_ptr.cast::<crate::host::SiftAdaptiveFilter>();
                    let init = a.p0.cast::<super::types::CConjunctInit>();
                    for (k, st) in
                        sift_pg_base::guard::opt_slice(af.st, info.npreds.max(0) as usize)
                            .iter()
                            .enumerate()
                    {
                        let dst = &mut *init.add(k);
                        dst.col = st.col;
                        dst.barrier_group = st.barrier_group;
                        dst.io_bytes_row = st.io;
                        if !a.b0 {
                            dst.pass_prior = st.pass;
                            dst.cpu_ns_row = st.cpu;
                        }
                    }
                    if a.b0 {
                        crate::host::sift_afilt_reset(af, init.cast(), af.io_cold);
                    }
                }
                21 => {
                    sift_f2_scan_stride_begin(a.rel, a.s, a.pin.cast(), a.pp.cast());
                    let info = CScanPgInfo::load(a.s);
                    if !info.flag(super::types::FLG_AF_SEEN_ANY) {
                        crate::f2::storage::part::marks::sift_f2_seed_filter(
                            a.rel,
                            (*a.pin).part,
                            (&raw const (*a.pin).desc).cast(),
                            info.preds,
                            info.npreds,
                            info.lf_ptr,
                        );
                    }
                }
                24 => {
                    a.b0 = if a.b2 {
                        sift_f2_part_dicts_answer(a.rel, a.s, a.e.cast(), a.b1, a.pin.cast(), a.px)
                    } else {
                        sift_f2_zones_answer(
                            a.rel,
                            a.s,
                            a.pin.cast(),
                            a.e.cast(),
                            a.b1,
                            a.desc.cast(),
                            a.px,
                        )
                    };
                }
                25 => {
                    let info = CScanPgInfo::load(a.s);
                    let cur_cx =
                        crate::f2::storage::col_delta::sift_cd_pg_mcxt_op(0, ptr::null_mut());
                    a.n = crate::f2::storage::part::prune::sift_f2_granule_spans(
                        a.rel,
                        (*a.pin).part,
                        a.f.cast(),
                        info.keys_ptr.cast(),
                        info.keyplan_ptr.cast(),
                        a.p0.cast(),
                        cur_cx,
                    );
                }
                26 => {
                    if a.b0 {
                        sift_f2_scan_pinned_frontier(
                            a.rel,
                            a.s,
                            a.schema.cast(),
                            a.pin.cast(),
                            a.pp.cast(),
                            a.p0,
                            a.n,
                            a.px,
                            a.snap,
                        );
                    } else {
                        let _ = crate::host::sift_f2_prefetch_spans(
                            a.rel,
                            (*a.pin).part.cast(),
                            (*a.pin).gdir,
                            a.p0.cast(),
                            a.n,
                        );
                    }
                }
                28 => {
                    let f = &*a.f.cast::<CSiftF2Rel>();
                    let rb = crate::f2::storage::l0::rowbuf::api::sift_rowbuf_new(
                        (&raw const f.spec).cast(),
                    );
                    let head = if a.g != PG_INVALID_BLOCK {
                        a.g
                    } else {
                        part_l0_head(a.rel, a.e)
                    };
                    crate::f2::storage::l0::ops::slab::sift_l0_slab_read_cols(
                        a.rel,
                        (*a.e).part_id,
                        head,
                        rb.cast(),
                        (&raw const f.spec),
                        a.snap,
                        if a.b0 { ptr::null() } else { a.p0.cast() },
                    );
                    a.p1 = rb.cast();
                }
                29 => {
                    let f = &*a.f.cast::<CSiftF2Rel>();
                    let rb = &*a.p0.cast::<CSiftRowBuf>();
                    let views = a.p1.cast::<crate::f2::storage::abi::structs::CColView>();
                    let used = a.p2.cast::<bool>();
                    for c in 0..f.ncols {
                        if a.b0 || *used.add(c as usize) {
                            *views.add(c as usize) =
                                crate::f2::storage::root::view::sift_f2_rowbuf_view(rb, c);
                        }
                    }
                    a.p3 = crate::host::sift_f2_scan_slab_bridge(a.s, rb.tid, rb.n).cast();
                }
                30 => {
                    walk_frontier(a);
                }
                31 => {
                    let info = CScanPgInfo::load(a.s);
                    a.p1 = crate::f2::manifest::mf::rt_tail::sift_plan_hydrate_tails(
                        a.rel,
                        a.p0.cast(),
                        info.cx,
                    )
                    .cast();
                }
                34 => {
                    let cb: unsafe extern "C" fn(
                        *mut sift_abi::HostF2Scan,
                        *mut c_void,
                        *const c_void,
                        *mut c_void,
                    ) = *(&raw const a.p0).cast();
                    cb(a.s, a.rel.cast(), a.p1, a.p2);
                }
                35 => {
                    let info = CScanPgInfo::load(a.s);
                    let mut mop = sift_pg_base::req!(CScanOp; s: a.s, p0: a.p0);
                    sift_scan_pg_misc_cb_c(4, &mut mop);
                    a.b0 = crate::f2::storage::l0::uniq::api::sift_f2_unique_lookup(
                        a.p0.cast(),
                        info.cx,
                        a.p1.cast(),
                    );
                    if !a.b0
                        && crate::f2::storage::l0::ops::stage_exports::sift_stage_has_pending(
                            mop.rel,
                        )
                    {
                        crate::f2::storage::l0::ops::stage::api::sift_stage_flush(mop.rel);
                    }
                }
                37 => {
                    let info = CScanPgInfo::load(a.s);
                    a.p0 = (crate::f2::manifest::mf::rt_tail::sift_plan_hydrated_get_matching(
                        a.rel,
                        info.cx,
                        Some(scan_part_match_cb),
                        a.s,
                    )
                    .cast_mut())
                    .cast();
                }
                43 => {
                    let info = CScanPgInfo::load(a.s);
                    let def = info.flag(super::types::FLG_SINK_DEFERRED);
                    let batch = super::types::CScanBatchView {
                        views: a.p0.cast(),
                        tid: a.p1.cast(),
                        live: a.p2.cast(),
                        scores: info.bscores,
                        maybe: a.p3.cast(),
                        part: info.part,
                        n: a.n,
                        batch_flags: if a.b0 {
                            super::types::SIFT_BATCH_HAS_COL_DELTA
                        } else {
                            0
                        },
                        _tail: if def {
                            [
                                super::sparse_run::sift_rs_scan_deferred_load_leaves as *const ()
                                    as usize as u64,
                                sift_f2_deferred_load_elems as *const () as usize as u64,
                                sift_f2_deferred_leaf_zone as *const () as usize as u64,
                                a.p4 as usize as u64,
                            ]
                        } else {
                            [0; 4]
                        },
                    };
                    sift_f2_call_sink(a.s, (&raw const batch).cast());
                }
                44 => {
                    sift_f2_scan_stride_mask(a.rel, a.part, a.pp.cast(), a.g, a.n, a.p0.cast());
                }
                45 => {
                    let mut tids_io = a.p0.cast::<u64>();
                    let mut any_dead = a.b0;
                    let mut dv_done = a.b1;
                    a.n = crate::host::sift_f2_scan_bridge_probe(
                        a.rel,
                        a.s,
                        (*a.pp).cd_map,
                        a.g,
                        a.lg.cast(),
                        a.gv.cast(),
                        a.dg,
                        a.px,
                        a.b2,
                        a.snap,
                        a.p1.cast(),
                        &mut tids_io,
                        a.p2.cast(),
                        &mut any_dead,
                        &mut dv_done,
                    );
                    a.p0 = tids_io.cast();
                    a.b0 = any_dead;
                    a.b1 = dv_done;
                    a.u0 = if a.n != 0 {
                        u64::from(sift_f2_filter_chunks(
                            a.rel,
                            a.s,
                            a.g,
                            a.lg.cast(),
                            a.gv.cast(),
                            a.pp.cast(),
                            a.p3.cast(),
                            a.p4.cast(),
                            a.p1.cast(),
                        ))
                    } else {
                        0
                    };
                }
                49 => {
                    let info = CScanPgInfo::load(a.s);
                    crate::host::sift_f2_sparse_preload_zones(
                        a.rel,
                        a.part.cast(),
                        a.p0,
                        a.schema.cast(),
                        info.preds.cast(),
                        info.npreds,
                        a.p1.cast(),
                        a.n as u32,
                        a.p2.cast(),
                        a.p3.cast(),
                    );
                }
                50 => {
                    let info = CScanPgInfo::load(a.s);
                    a.p2 = crate::host::sift_f2_prune_preload_zones(
                        a.rel,
                        info.zones.cast(),
                        info.nzones,
                        a.part.cast(),
                        a.p0,
                        ptr::null_mut(),
                    )
                    .cast();
                }
                51 | 52 => {
                    let (rel, s, sc, pt, p0, p1) =
                        (a.rel, a.s, a.schema.cast(), a.part, a.p0, a.p1.cast());
                    if op == 51 {
                        a.p4 = crate::host::sift_f2_zones_filter_batch(
                            rel,
                            s,
                            sc,
                            pt.cast(),
                            p0,
                            p1,
                            a.p2.cast(),
                            a.p3,
                            a.n as u32,
                            a.p5,
                            a.k,
                        )
                        .cast();
                    } else {
                        a.b0 = crate::host::sift_f2_zones_exclude_part(
                            rel,
                            s,
                            sc,
                            pt.cast(),
                            p0,
                            p1,
                            a.g,
                            a.n as u32,
                            a.p2,
                            a.k,
                        );
                    }
                }
                54 => {
                    let all_dir = sift_part_granule_dir(a.rel, a.part);
                    let ng = (*a.part).hdr.ngranules as usize;
                    if let Ok(rows_p) = crate::f2::storage::common::pg_alloc_in(
                        crate::f2::storage::col_delta::sift_cd_pg_mcxt_op(0, ptr::null_mut()),
                        ng.max(1) * size_of::<u16>(),
                        false,
                    ) {
                        let rp = rows_p.cast::<u16>();
                        for gg in 0..ng {
                            *rp.add(gg) = (*all_dir.add(gg)).nrows;
                        }
                        a.p0 = crate::f2::storage::l0::delvec::api::sift_dv_read(
                            a.rel,
                            a.desc.cast(),
                            (*a.e).part_id as u32,
                            rp,
                        )
                        .cast();
                        crate::c::sift_host_free(rp);
                    }
                    crate::c::sift_host_free(all_dir);
                }
                55 => {
                    let info = CScanPgInfo::load(a.s);
                    let call_old = if !info.caller_cx.is_null() {
                        crate::f2::storage::col_delta::sift_cd_pg_mcxt_op(2, info.caller_cx)
                    } else {
                        ptr::null_mut()
                    };
                    let f: unsafe extern "C" fn(*mut c_void, *const c_void) -> bool =
                        *(&raw const info.gran_sink).cast();
                    a.b0 = f(info.gran_arg, a.p0);
                    if !info.caller_cx.is_null() {
                        let _ = crate::f2::storage::col_delta::sift_cd_pg_mcxt_op(2, call_old);
                    }
                }
                57 => {
                    let cb = if a.b0 {
                        super::sparse_run::sift_rs_scan_group_load_leaves as *const u8
                    } else {
                        ptr::null()
                    };
                    let parent =
                        crate::f2::manifest::fm_entry::sift_cdi_schema_parent(a.schema, a.cx);
                    crate::f2::manifest::fm_entry::sift_cdi_patch_granule(
                        a.p0.cast(),
                        (*a.schema).ncols,
                        parent,
                        a.p1.cast(),
                        a.p2.cast(),
                        a.n,
                        a.cx,
                        cb.cast(),
                        a.p3,
                    );
                }
                _ => {}
            }
        })
    }
}
fn walk_frontier(a: &CScanOp) {
    unsafe {
        sift_f2_walk_units_frontier(
            a.rel,
            a.s.cast(),
            a.p0,
            a.snap,
            a.p1.cast(),
            a.n,
            a.p2,
            a.p3,
        );
    }
}
