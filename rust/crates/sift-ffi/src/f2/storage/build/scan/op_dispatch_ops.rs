//! Rust-side `CScanOp` op match body (ops 2..59), split out of
//! `scan_ffi/op_dispatch.rs` to stay under the 1,000-line ceiling.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_host::SiftError;

use crate::f2d_storage_ffi::compact_core_ffi::pg_try::pg_try;

use super::op_dispatch::*;
use super::types::{CScanOp, CScanPgInfo};

pub(super) fn dispatch_scan_pg_op_rs(op: c_int, a: &mut CScanOp) -> Result<(), SiftError> {
    let ap: *mut CScanOp = a;
    unsafe {
        pg_try(move || {
            let a = &mut *ap;
            match op {
                2 => {
                    a.n = c_int::from(sift_part_read_nonnull_rows(
                        a.rel,
                        a.part.cast(),
                        a.p0.cast(),
                        a.k,
                        a.p1.cast(),
                        a.g as u16,
                    ));
                }
                4 => {
                    let kind = if a.b0 {
                        SIFT_DICT_KIND_FSST
                    } else {
                        SIFT_DICT_KIND_STR
                    };
                    let dict = sift_part_dict_load(a.rel, a.part.cast(), a.k, kind);
                    let cf = &mut *a.p0.cast::<super::types::CSiftCfiltPred>();
                    a.b1 = !dict.is_null();
                    a.u0 = 0;
                    if !dict.is_null() && !a.b0 {
                        let dc =
                            sift_dict_pred_prepare(a.p1, (*dict).n, (*dict).off, (*dict).bytes);
                        cf.part = dc;
                        let dcr = &*dc.cast::<CSiftDictPredCache>();
                        a.u0 = u64::from(dcr.n_matches) + u64::from(dcr.n_maybe);
                    } else if !dict.is_null() {
                        cf.fsst_part = sift_fsst_pred_prepare((*dict).fsst, a.p1);
                    }
                }
                5 => {
                    let col_def = (*a.schema).cols.cast::<CColDef>().add(a.k as usize);
                    a.b0 = if a.b1 {
                        crate::f2d_storage_ffi::trampolines_api::sift_f2_exc_blocks_part_pred(
                            a.rel,
                            a.part.cast(),
                            col_def,
                            a.p0.cast(),
                            a.p1.cast(),
                            a.n,
                            a.k,
                        )
                    } else {
                        crate::f2d_storage_ffi::part_pin_scan_ffi::sift_f2_exc_blocks_pred(
                            a.rel,
                            a.pin.cast(),
                            a.part.cast(),
                            col_def,
                            a.p0.cast(),
                            a.p1.cast(),
                            a.n,
                            a.g,
                            a.k,
                        )
                    };
                }
                6 => {
                    a.p0 = crate::f2d_storage_ffi::trampolines_api::sift_skip_open(
                        a.rel,
                        a.part.cast(),
                    )
                    .cast();
                }
                7 => {
                    let info = CScanPgInfo::load(a.s);
                    let col_def = (*a.schema).cols.cast::<CColDef>().add(a.k as usize);
                    let cf = &*a.p3.cast::<super::types::CSiftCfiltPred>();
                    let pset = info.psets.cast::<u8>().add(a.n as usize * 88).cast();
                    a.p0 = crate::f2d_storage_ffi::trampolines_api::sift_skip_query(
                        a.p1.cast(),
                        col_def.cast(),
                        a.p2.cast(),
                        cf.part.cast(),
                        pset,
                    )
                    .cast();
                }
                8 => {
                    let mut kind: c_int = 0;
                    a.n = crate::f2d_storage_ffi::trampolines_api::sift_skip_probe_kind(
                        a.rel,
                        a.part.cast(),
                        a.p0.cast(),
                        a.p1.cast(),
                        a.g,
                        a.b0,
                        &mut kind,
                    );
                    a.k = kind;
                }
                9 => {
                    a.u0 = sift_lazy_granule_load(a.rel, a.lg.cast(), a.p0.cast(), a.n);
                }
                10 => {
                    sift_lazy_granule_open_desc(
                        a.rel,
                        a.part.cast(),
                        a.g,
                        a.p0.cast(),
                        a.lg.cast(),
                    );
                }
                11 => {
                    *a.gv.cast::<CSiftGranuleView>() = sift_granule_open_part(
                        a.rel,
                        a.part.cast(),
                        (*a.lg).rec.cast(),
                        (*a.lg).gd.data_len,
                        &raw const (*a.lg).gd,
                    );
                }
                12 => {
                    a.p0 = if a.k >= 0 {
                        crate::f2d_storage_ffi::trampolines_api::sift_f2_pin_zones(
                            a.rel,
                            a.pin.cast(),
                            a.k,
                        )
                        .cast_mut()
                    } else if a.k == -1 {
                        crate::r3_f2_gp_ffi::gbuf_ffi::gbuf::sift_f2_pin_tidx(a.rel, a.pin.cast())
                            .cast_mut()
                    } else {
                        crate::r3_f2_gp_ffi::gbuf_ffi::dv::sift_f2_pin_dv_granule(
                            a.rel,
                            a.pin.cast(),
                            a.g,
                        )
                        .cast_mut()
                        .cast()
                    };
                }
                13 => {
                    a.b0 = crate::f2e_f2agg_ffi::scan_zones::sift_f2_zones_exclude(
                        a.rel,
                        a.s,
                        a.schema.cast(),
                        a.pin.cast(),
                        a.g,
                        a.u0 as u32,
                        a.p0,
                        a.n,
                    );
                }
                14 => {
                    let info = CScanPgInfo::load(a.s);
                    a.n = crate::f2_storage::store::scan_rows::sift_f2_dyn_prune_granule(
                        a.rel,
                        a.schema,
                        a.pin,
                        info.dyn_preds.cast(),
                        info.ndyn_preds,
                        a.g,
                        a.p0.cast(),
                        false,
                    );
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
                17 => sift_cfstr_memo_open(a.cx),
                18 => sift_f2_call_sink(a.s, a.p0),
                19 => {
                    a.n = c_int::from(crate::r3_f2_gp_ffi::delvec_ffi::api::sift_dv_mask64(
                        a.dg.cast(),
                        a.snap,
                        a.p0.cast(),
                    ));
                }
                20 => {
                    let info = CScanPgInfo::load(a.s);
                    let af = &mut *info
                        .lf_ptr
                        .cast::<crate::agg_plan_ffi::filter_adapt::SiftAdaptiveFilter>();
                    let init = a.p0.cast::<super::types::CConjunctInit>();
                    for k in 0..info.npreds.max(0) as usize {
                        let st = &*af.st.add(k);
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
                        crate::agg_plan_ffi::filter_adapt::sift_afilt_reset(
                            af,
                            init.cast(),
                            af.io_cold,
                        );
                    }
                }
                21 => {
                    sift_f2_scan_stride_begin(a.rel, a.s, a.pin.cast(), a.pp.cast());
                    let info = CScanPgInfo::load(a.s);
                    if !info.flag(super::types::FLG_AF_SEEN_ANY) {
                        crate::f2d_storage_ffi::marks_ffi::sift_f2_seed_filter(
                            a.rel,
                            (*a.pin).part.cast(),
                            (&raw const (*a.pin).desc).cast(),
                            info.preds,
                            info.npreds,
                            info.lf_ptr,
                        );
                    }
                }
                22 => {
                    let info = CScanPgInfo::load(a.s);
                    let mut tids_unneeded = info.flag(FLG_TIDS_UNNEEDED);
                    a.b0 = sift_f2_call_part_sink(a.s, a.desc.cast(), a.b1, &mut tids_unneeded);
                    sift_scan_pg_set(a.s, 1, usize::from(tids_unneeded));
                }
                23 => {
                    a.p0 =
                        sift_f2_scan_point(a.rel, a.s, a.schema.cast(), a.pin.cast(), a.b0, a.p1);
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
                        crate::f2_storage::col_delta::sift_cd_pg_mcxt_op(0, ptr::null_mut());
                    a.n = crate::f2d_storage_ffi::prune_ffi::sift_f2_granule_spans(
                        a.rel,
                        (*a.pin).part.cast(),
                        a.f,
                        info.keys_ptr.cast(),
                        info.keyplan_ptr,
                        a.p0.cast(),
                        cur_cx.cast(),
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
                        let _ = crate::r3_col_ffi::prefetch_pg::sift_f2_prefetch_spans(
                            a.rel,
                            (*a.pin).part.cast(),
                            (*a.pin).gdir.cast(),
                            a.p0.cast(),
                            a.n,
                        );
                    }
                }
                27 => {
                    let pin = crate::f2d_storage_ffi::trampolines_api::sift_f2_scan_pin(
                        a.rel,
                        a.desc.cast(),
                        (*a.e).part_id as u32,
                    );
                    a.pin = sift_f2_pin_hold(pin).cast();
                }
                28 => {
                    let f = &*a.f.cast::<CSiftF2Rel>();
                    let rb = crate::r3_f2_gp_ffi::rowbuf_ffi::api::sift_rowbuf_new(
                        (&raw const f.spec).cast(),
                    );
                    let head = if a.g != PG_INVALID_BLOCK {
                        a.g
                    } else {
                        part_l0_head(a.rel, a.e)
                    };
                    crate::r3_f2_gp_ffi::l0_ffi::slab::sift_l0_slab_read_cols(
                        a.rel,
                        (*a.e).part_id,
                        head,
                        rb.cast(),
                        (&raw const f.spec).cast(),
                        a.snap,
                        if a.b0 { ptr::null() } else { a.p0.cast() },
                    );
                    a.p1 = rb.cast();
                }
                29 => {
                    let f = &*a.f.cast::<CSiftF2Rel>();
                    let rb = &*a.p0.cast::<CSiftRowBuf>();
                    let views = a.p1.cast::<crate::f2e_f2agg_ffi::pred::CColView>();
                    let used = a.p2.cast::<bool>();
                    for c in 0..f.ncols {
                        if a.b0 || *used.add(c as usize) {
                            *views.add(c as usize) =
                                crate::f2d_storage_ffi::view_api::sift_f2_rowbuf_view(rb, c);
                        }
                    }
                    a.p3 = crate::f2e_f2agg_ffi::scan_bridge::sift_f2_scan_slab_bridge(
                        a.s, rb.tid, rb.n,
                    )
                    .cast();
                }
                30 => {
                    sift_f2_walk_units_frontier(
                        a.rel,
                        a.s,
                        a.p0,
                        a.snap,
                        a.p1.cast(),
                        a.n,
                        a.p2,
                        a.p3,
                    );
                }
                31 => {
                    let info = CScanPgInfo::load(a.s);
                    a.p1 = crate::f2_fsm_manifest_ffi::mf_rt_tail::sift_plan_hydrate_tails(
                        a.rel,
                        a.p0.cast(),
                        info.cx.cast(),
                    )
                    .cast();
                }
                32 => {
                    crate::f2d_storage_ffi::compact_core_ffi::vac_maint_api::sift_f2_maint_note_parts(
                        a.rel, a.e, 1, false,
                    );
                }
                33 => {
                    a.p0 = crate::f2d_storage_ffi::f2_root_ffi::sift_f2_pending_index_head(
                        a.rel,
                        (*a.e).part_id,
                        a.g,
                        a.snap,
                        a.px,
                    );
                }
                34 => {
                    let cb: unsafe extern "C" fn(
                        *mut c_void,
                        *mut c_void,
                        *const c_void,
                        *mut c_void,
                    ) = *(&raw const a.p0).cast();
                    cb(a.s, a.rel, a.p1, a.p2);
                }
                35 => {
                    let info = CScanPgInfo::load(a.s);
                    let mut mop = CScanOp {
                        s: a.s,
                        p0: a.p0,
                        ..Default::default()
                    };
                    sift_scan_pg_misc_cb_c(4, &mut mop);
                    a.b0 = crate::r3_f2_gp_ffi::uniq_ffi::api::sift_f2_unique_lookup(
                        a.p0,
                        info.cx,
                        a.p1.cast(),
                    );
                    if !a.b0
                        && crate::r3_f2_gp_ffi::l0_ffi::stage_exports::sift_stage_has_pending(
                            mop.rel,
                        )
                    {
                        crate::r3_f2_gp_ffi::l0_ffi::stage_api::sift_stage_flush(mop.rel);
                    }
                }
                37 => {
                    let info = CScanPgInfo::load(a.s);
                    a.p0 = crate::f2_fsm_manifest_ffi::mf_rt_tail::sift_plan_hydrated_get_matching(
                        a.rel,
                        info.cx.cast(),
                        scan_part_match_cb as *const c_void,
                        a.s,
                    )
                    .cast_mut();
                }
                40 => {
                    let views = a.p0.cast::<crate::f2e_f2agg_ffi::pred::CColView>();
                    let vslot = views.add(a.k as usize);
                    if (*vslot).isnull.is_null() {
                        let col_def = (*a.schema).cols.cast::<CColDef>().add(a.k as usize);
                        *vslot = crate::f2d_storage_ffi::view_api::sift_f2_decode_view(
                            col_def.cast(),
                            a.gv.cast(),
                            a.k,
                            a.n,
                            a.b0,
                            a.p1.cast(),
                            a.g as c_int,
                        );
                    }
                    if a.b1 {
                        crate::f2d_storage_ffi::view_api::sift_f2_decode_payloads(
                            a.gv.cast(),
                            a.k,
                            vslot,
                        );
                    }
                }
                41 => {
                    if a.b0 {
                        crate::f2e_f2agg_ffi::scan_chunk_filter::sift_f2_scan_decode_pred_views(
                            a.s,
                            a.schema.cast(),
                            a.gv.cast(),
                            a.p0.cast(),
                            a.n,
                            a.p1.cast(),
                            a.k,
                            a.p2.cast(),
                        );
                    } else {
                        crate::f2e_f2agg_ffi::scan_chunk_filter::sift_f2_scan_decode_payload_views(
                            a.s,
                            a.schema.cast(),
                            a.gv.cast(),
                            a.n,
                            a.p1.cast(),
                            a.k,
                            a.p2.cast(),
                        );
                    }
                }
                42 => sift_granule_tids_head(a.gv.cast(), a.n, a.p0.cast()),
                43 => {
                    let info = CScanPgInfo::load(a.s);
                    let def = info.flag(super::types::FLG_SINK_DEFERRED);
                    let batch = super::types::CSiftF2Batch {
                        views: a.p0.cast(),
                        tid: a.p1.cast(),
                        live: a.p2.cast(),
                        scores: info.bscores,
                        maybe: a.p3.cast(),
                        part: info.part,
                        n: a.n,
                        _pad0: 0,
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
                    sift_f2_scan_stride_mask(
                        a.rel,
                        a.part.cast(),
                        a.pp.cast(),
                        a.g,
                        a.n,
                        a.p0.cast(),
                    );
                }
                45 => {
                    let mut tids_io = a.p0.cast::<u64>();
                    let mut any_dead = a.b0;
                    let mut dv_done = a.b1;
                    a.n = crate::f2e_f2agg_ffi::scan_bridge::sift_f2_scan_bridge_probe(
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
                46 => sift_f2_sink_verdict(a.s, a.k, a.p0.cast(), a.p1.cast(), a.n),
                47 => {
                    a.p0 = crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_open_desc(
                        a.rel,
                        a.desc.cast(),
                        (*a.e).part_id as u32,
                    );
                }
                48 => {
                    *a.p0.cast::<CGranuleDesc>() = sift_part_read_gdesc(a.rel, a.part.cast(), a.g);
                }
                49 => {
                    let info = CScanPgInfo::load(a.s);
                    crate::f2e_f2agg_ffi::scan_zones::sift_f2_sparse_preload_zones(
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
                    a.p2 = crate::f2e_f2agg_ffi::scan_zones::sift_f2_prune_preload_zones(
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
                    let (rel, s, sc, pt, p0, p1) = (
                        a.rel,
                        a.s,
                        a.schema.cast(),
                        a.part.cast(),
                        a.p0,
                        a.p1.cast(),
                    );
                    if op == 51 {
                        a.p4 = crate::f2e_f2agg_ffi::scan_zones::sift_f2_zones_filter_batch(
                            rel,
                            s,
                            sc,
                            pt,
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
                        a.b0 = crate::f2e_f2agg_ffi::scan_zones::sift_f2_zones_exclude_part(
                            rel, s, sc, pt, p0, p1, a.g, a.n as u32, a.p2, a.k,
                        );
                    }
                }
                54 => {
                    let all_dir = sift_part_granule_dir(a.rel, a.part.cast());
                    let ng = (*a.part).hdr.ngranules as usize;
                    if let Ok(rows_p) = crate::r3_f2_pc_ffi::pg_alloc_in(
                        crate::f2_storage::col_delta::sift_cd_pg_mcxt_op(0, ptr::null_mut()),
                        ng.max(1) * size_of::<u16>(),
                        false,
                    ) {
                        let rp = rows_p.cast::<u16>();
                        for gg in 0..ng {
                            *rp.add(gg) = (*all_dir.add(gg)).nrows;
                        }
                        a.p0 = crate::r3_f2_gp_ffi::delvec_ffi::api::sift_dv_read(
                            a.rel,
                            a.desc.cast(),
                            (*a.e).part_id as u32,
                            rp,
                        )
                        .cast();
                        crate::c_host::sift_host_free(rp.cast());
                    }
                    crate::c_host::sift_host_free(all_dir.cast());
                }
                55 => {
                    let info = CScanPgInfo::load(a.s);
                    let call_old = if !info.caller_cx.is_null() {
                        crate::f2_storage::col_delta::sift_cd_pg_mcxt_op(2, info.caller_cx)
                    } else {
                        ptr::null_mut()
                    };
                    let f: unsafe extern "C" fn(*mut c_void, *const c_void) -> bool =
                        *(&raw const info.gran_sink).cast();
                    a.b0 = f(info.gran_arg, a.p0);
                    if !info.caller_cx.is_null() {
                        let _ = crate::f2_storage::col_delta::sift_cd_pg_mcxt_op(2, call_old);
                    }
                }
                56 => {
                    let st = crate::f2_storage::store::sift_f2_store_open(a.rel);
                    a.b0 = crate::r3_f2_gp_ffi::gbuf_ffi::pin_cache::sift_f2_pin_is_cached(
                        a.rel,
                        st.cast(),
                        a.desc.cast(),
                    );
                }
                57 => {
                    let cb: *const c_void = if a.b0 {
                        super::sparse_run::sift_rs_scan_group_load_leaves as *const c_void
                    } else {
                        ptr::null()
                    };
                    let parent = crate::r3_f2_fm_ffi::fm_entry_ffi::sift_cdi_schema_parent(
                        a.schema.cast(),
                        a.cx.cast(),
                    );
                    crate::r3_f2_fm_ffi::fm_entry_ffi::sift_cdi_patch_granule(
                        a.p0.cast(),
                        (*a.schema).ncols,
                        parent,
                        a.p1.cast(),
                        a.p2.cast(),
                        a.n,
                        a.cx.cast(),
                        cb,
                        a.p3,
                    );
                }
                58 => {
                    let info = CScanPgInfo::load(a.s);
                    crate::f2d_storage_ffi::marks_ffi::sift_f2_seed_filter(
                        a.rel,
                        a.part.cast(),
                        a.desc.cast(),
                        info.preds,
                        info.npreds,
                        info.lf_ptr,
                    );
                }
                59 => {
                    let info = CScanPgInfo::load(a.s);
                    a.n = crate::f2d_storage_ffi::point_dir_ffi::ext::sift_point_cands_verify(
                        info.cands.cast(),
                        a.gv.cast(),
                        a.p0.cast(),
                        a.n,
                    );
                    a.k = (*info.cands).pred_idx;
                    a.g = (*(*info.cands).pred).col as u32;
                }
                _ => {}
            }
        })
    }
}
