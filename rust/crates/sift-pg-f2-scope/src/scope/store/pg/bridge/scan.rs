use crate::f2::cube::abi::{SiftScopeDirtyC, SiftScopePairMapC};
use crate::scope::store::abi::CScopeStorageFull;
use crate::scope::store::added_rows::CSiftF2ScopeAdded;
use crate::scope::store::caches::CSiftScopeSpan;
use crate::scope::store::list::meas_rt::CVariantExcSummary;
use crate::scope::store::map_cells::CSiftStrCell;
use crate::scope::store::over::core::{CSiftF2ScopeCell, CSiftMeasMask};
use crate::scope::store::pg::host_try_copy;
use crate::scope::store::pg::phase_stats::{sift_pg_mcxt_create, sift_pg_mcxt_of};
use crate::scope::store::refresh::budget::CSiftF2PartDiff;
use crate::scope::store::scan_storage::CSiftScopeStorage;
use crate::scope::store::structs::{CScopeHandle, CScopeParts, CScopeSlot};
use crate::scope::store::types::{CGenMap, CScopeGranSource};
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::ffi::{CSiftGranuleDesc, CSiftManifestScopeRef};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::abi::sift_types::CSiftPartDesc;
pub(crate) struct SiftPgOverCachedSlabCellsArgs<'a0> {
    pub(crate) p: *mut CScopeParts,
    pub(crate) cslab_idx: u32,
    pub(crate) grp: *const *const CSiftF2ScopeAdded,
    pub(crate) cnt: i32,
    pub(crate) rows: *const CSiftF2ScopeAdded,
    pub(crate) leaves: *const i32,
    pub(crate) nl: i32,
    pub(crate) cells: *mut CSiftF2ScopeCell,
    pub(crate) out_cx: *mut sift_abi::HostMemCtx,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_pg_over_cached_slab_cells(
    SiftPgOverCachedSlabCellsArgs {
        p,
        cslab_idx,
        grp,
        cnt,
        rows,
        leaves,
        nl,
        cells,
        out_cx,
        err,
    }: SiftPgOverCachedSlabCellsArgs<'_>,
) -> SiftStatus {
    unsafe {
        host_try_copy(err, || {
            let added = (*p)
                .added
                .cast::<crate::scope::store::slot_abi::CScopeRowSetFull>();
            let cslab = (*added).cslabs.add(cslab_idx as usize);
            crate::scope::store::over::delta_rt::sift_f2s_cached_slab_cells(
                crate::scope::store::over::delta_rt::SiftF2sCachedSlabCellsArgs {
                    p_ptr: p,
                    sref_ptr: &*cslab,
                    order: grp.cast(),
                    count: cnt,
                    base: rows.cast(),
                    leaves,
                    nleaves: nl,
                    cells: cells.cast(),
                    out: out_cx,
                },
            );
        })
    }
}
pub(crate) unsafe fn sift_pg_over_cx_ensure(
    p: *mut crate::scope::store::structs::CScopeParts,
    slot: *mut *mut sift_abi::HostMemCtx,
    name: *const c_char,
    out: *mut *mut sift_abi::HostMemCtx,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if (*slot).is_null() {
            let mut cx = ptr::null_mut();
            crate::try_status!(sift_pg_mcxt_create(
                sift_pg_mcxt_of(p),
                name,
                false,
                &mut cx,
                err
            ));
            *slot = cx;
        }
        *out = *slot;
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_pg_over_gcx_reset(
    p: *mut crate::scope::store::structs::CScopeParts,
    out: &mut *mut sift_abi::HostMemCtx,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut cx = ptr::null_mut();
    crate::try_status!(unsafe {
        sift_pg_over_cx_ensure(
            p,
            (&raw mut (*p).gcx),
            c"sift scope granule".as_ptr(),
            &mut cx,
            err,
        )
    });
    let st2 = unsafe { crate::scope::store::pg::access::sift_f2s_pg_memory_context_reset(cx, err) };
    *out = cx;
    st2
}
/* ---- Scan / Build / Bridge / W4 / V3 / Pck2 Bridges ---- */
pub(crate) struct SiftPgScanPartsNewArgs<'a0, 'a1> {
    pub(crate) rel: *mut HostRel,
    pub(crate) store: *mut sift_pg_table::types::CSiftF2Store,
    pub(crate) heap: *mut HostRel,
    pub(crate) cfg: *const c_void,
    pub(crate) snap: *mut sift_abi::HostSnap,
    pub(crate) pm: *mut c_void,
    pub(crate) cap: i32,
    pub(crate) out: &'a0 mut *mut crate::scope::store::structs::CScopeParts,
    pub(crate) err: &'a1 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_pg_scan_parts_new(
    SiftPgScanPartsNewArgs {
        rel,
        store,
        heap,
        cfg,
        snap,
        pm,
        cap,
        out,
        err,
    }: SiftPgScanPartsNewArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        *out = ptr::null_mut();
        host_try_copy(err, || {
            *out = crate::scope::store::ent_rt::sift_f2s_parts_new(
                rel,
                store,
                heap,
                cfg.cast(),
                snap,
                pm,
                cap,
            )
            .cast()
        })
    }
}
pub(crate) unsafe fn sift_pg_scan_parts_add(
    p: *mut crate::scope::store::structs::CScopeParts,
    d: *const CSiftPartDesc,
    part_id: u64,
    base: u32,
    ng: u32,
    out: &mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = ptr::null_mut();
        host_try_copy(err, || {
            *out = crate::scope::store::ent_rt::sift_f2s_parts_add(p, d, part_id, base, ng).cast()
        })
    }
}
pub(crate) unsafe fn sift_pg_scan_source(
    p: *mut crate::scope::store::structs::CScopeParts,
    out: *mut CScopeGranSource,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(err, || {
            let src = crate::scope::store::ent_cb_rt::sift_f2s_source(p);
            ptr::copy_nonoverlapping(
                (&raw const src).cast::<u8>(),
                out.cast::<u8>(),
                core::mem::size_of::<CScopeGranSource>(),
            );
        })
    }
}
pub(crate) unsafe fn sift_pg_scan_granule_done(
    p: *mut crate::scope::store::structs::CScopeParts,
    s: *mut c_void,
    gi: u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(err, || {
            crate::scope::store::build_rt::sift_f2s_granule_done(p, s.cast(), gi);
        })
    }
}
pub(crate) unsafe fn sift_pg_scan_sibling_preagg_open(
    heap: *mut HostRel,
    rel: *mut HostRel,
    store: *mut sift_pg_table::types::CSiftF2Store,
    cfg: *const c_void,
    excl_leaf: i32,
    out: &mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = ptr::null_mut();
        host_try_copy(err, || {
            *out = crate::scope::store::sibling_preagg_rt::sift_f2s_sibling_preagg_open(
                heap,
                rel,
                store.cast(),
                cfg.cast(),
                excl_leaf,
            )
            .cast()
        })
    }
}
pub(crate) unsafe fn sift_pg_scan_build_try_preagg(
    b: *mut crate::cube::abi::RustScopeBuild,
    src: *const CScopeGranSource,
    g: u32,
    ng: u32,
    ok_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *ok_out = false;
        host_try_copy(err, || {
            *ok_out =
                crate::f2::cube::api_build::sift_scope_build_try_preagg_part(b, src.cast(), g, ng)
        })
    }
}
pub(crate) unsafe fn sift_pg_scan_build_on_granule(
    b: *mut crate::cube::abi::RustScopeBuild,
    src: *const CScopeGranSource,
    g: u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(err, || {
            crate::f2::cube::api::sift_scope_build_on_granule(b, src.cast(), g);
        })
    }
}
pub(crate) unsafe fn sift_pg_build_set_list_cube(
    b: *mut crate::cube::abi::RustScopeBuild,
    data: *const c_char,
    len: u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(err, || {
            crate::f2::cube::api_build::sift_scope_build_set_list_cube(b, data, len);
        })
    }
}
pub(crate) unsafe fn sift_pg_w4_build_seed_strs(
    b: &mut crate::cube::abi::RustScopeBuild,
    strs: *const *const c_char,
    lens: *const u32,
    n: u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(err, || {
            crate::f2::cube::api_build::sift_scope_build_seed_strs(b, strs, lens, n);
        })
    }
}
pub(crate) struct SiftPgBridgeCoverageArgs<'a0, 'a1, 'a2> {
    pub(crate) base: *mut sift_abi::HostRel,
    pub(crate) ret: *const u64,
    pub(crate) nret: u32,
    pub(crate) live: *const CGenMap,
    pub(crate) nm: *const CGenMap,
    pub(crate) cov: *mut CGenMap,
    pub(crate) ur: &'a0 mut u64,
    pub(crate) ok_out: &'a1 mut bool,
    pub(crate) err: &'a2 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_pg_bridge_coverage(
    SiftPgBridgeCoverageArgs {
        base,
        ret,
        nret,
        live,
        nm,
        cov,
        ur,
        ok_out,
        err,
    }: SiftPgBridgeCoverageArgs<'_, '_, '_>,
) -> SiftStatus {
    unsafe {
        *ok_out = false;
        host_try_copy(err, || {
            *ok_out = crate::scope::store::bridge_rt::sift_f2s_bridge_coverage(
                base.cast(),
                ret,
                nret,
                &*live,
                &*nm,
                cov,
                ur,
            )
        })
    }
}
pub(crate) unsafe fn sift_pg_meta_map(
    m: *const crate::cube::abi::SiftScopeMetaC,
    out: *mut CGenMap,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(err, || {
            crate::scope::store::cur_rt::sift_f2s_meta_map(m, out);
        })
    }
}
pub(crate) unsafe fn sift_pg_gen_map_init(
    gm: *mut CGenMap,
    cap: u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(err, || {
            crate::scope::store::slot_rt::sift_f2s_gen_map_init(gm, cap);
        })
    }
}
pub(crate) unsafe fn sift_pg_scope_dirty_fast(
    meta: *const c_void,
    edits: *mut SiftScopePairMapC,
    members: *const i64,
    nm: u32,
    dirty_out: &mut *mut SiftScopeDirtyC,
    nd_out: &mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *dirty_out = ptr::null_mut();
        *nd_out = 0;
        host_try_copy(err, || {
            *nd_out = crate::f2::cube::api_io::sift_scope_dirty_fast(
                meta.cast(),
                edits,
                members,
                nm,
                dirty_out,
            )
        })
    }
}
pub(crate) struct SiftPgW4ScopeOpenRawArgs<'a0, 'a1> {
    pub(crate) storage: *const CSiftScopeStorage,
    pub(crate) ord: i32,
    pub(crate) snap: *mut sift_abi::HostSnap,
    pub(crate) excl_col: i32,
    pub(crate) overlay: bool,
    pub(crate) keys: *const i64,
    pub(crate) nkeys: u32,
    pub(crate) km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    pub(crate) measures: CSiftMeasMask,
    pub(crate) dim_mask: u32,
    pub(crate) maps: *const c_void,
    pub(crate) span: CSiftScopeSpan,
    pub(crate) distinct: bool,
    pub(crate) complete_maps: bool,
    pub(crate) dim_bins: bool,
    pub(crate) out: &'a0 mut *mut CScopeHandle,
    pub(crate) err: &'a1 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_pg_w4_scope_open_raw(
    SiftPgW4ScopeOpenRawArgs {
        storage,
        ord,
        snap,
        excl_col,
        overlay,
        keys,
        nkeys,
        km,
        measures,
        dim_mask,
        maps,
        span,
        distinct,
        complete_maps,
        dim_bins,
        out,
        err,
    }: SiftPgW4ScopeOpenRawArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        host_try_copy(err, || {
            *out = crate::scope::store::open_rt::sift_f2s_scope_open(
                crate::scope::store::open_rt::SiftF2sScopeOpenArgs {
                    storage_ptr: storage,
                    ord,
                    snap,
                    excl_col,
                    live: overlay,
                    keys,
                    nkeys,
                    km,
                    measures,
                    dim_mask,
                    maps,
                    span,
                    distinct,
                    complete_maps,
                    dim_bins,
                },
            )
        })
    }
}
pub(crate) unsafe fn sift_pg_w4_close_reader(
    sc: *mut CScopeHandle,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(err, || {
            crate::scope::store::open_rt::sift_f2s_close_reader(&mut *sc);
        })
    }
}
pub(crate) unsafe fn sift_pg_w4_readiness(
    rel: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    out: &mut i32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(err, || {
            *out = crate::scope::store::cur_rt::sift_f2s_readiness(rel, snap)
        })
    }
}
pub(crate) unsafe fn sift_pg_w4_cursor_part(
    scan: *mut crate::scope::store::list::meas_rt::CScopeCursor,
    i: u32,
    out: *mut *mut CScopeParts,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(err, || {
            *out = crate::scope::store::storage_api::sift_f2s_cursor_part(scan.cast(), i)
        })
    }
}
pub(crate) struct SiftPgW4GranuleElemsArgs<'a0, 'a1, 'a2> {
    pub(crate) rel: *mut HostRel,
    pub(crate) part: *mut sift_pg_col::host::types::CSiftPart,
    pub(crate) g: u32,
    pub(crate) want: *const bool,
    pub(crate) parent: i32,
    pub(crate) child: i32,
    pub(crate) out: &'a0 mut *mut CSiftStrCell,
    pub(crate) n_out: &'a1 mut u32,
    pub(crate) err: &'a2 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_pg_w4_granule_elems(
    SiftPgW4GranuleElemsArgs {
        rel,
        part,
        g,
        want,
        parent,
        child,
        out,
        n_out,
        err,
    }: SiftPgW4GranuleElemsArgs<'_, '_, '_>,
) -> SiftStatus {
    unsafe {
        host_try_copy(err, || {
            *out = crate::scope::store::cfg::api::sift_f2s_granule_elems(
                rel, part, g, want, parent, child, n_out,
            )
        })
    }
}
pub(crate) unsafe fn sift_pg_w4_slot_exc(
    p: *mut CScopeParts,
    s: *mut CScopeSlot,
    out: &mut *const CVariantExcSummary,
    n_out: &mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(err, || {
            *out = crate::scope::store::slot_rt::sift_f2s_slot_exc(p, s, n_out)
        })
    }
}
pub(crate) unsafe fn sift_pg_w4_slot_zone_flags(
    p: *mut CScopeParts,
    s: *mut CScopeSlot,
    leaf: i32,
    g: u32,
    flags_out: &mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(err, || {
            *flags_out = crate::scope::store::slot_meta_rt::sift_f2s_slot_zone(p, s, leaf, g).flags
        })
    }
}
pub(crate) unsafe fn sift_pg_w4_slot_granule_cols(
    p: *mut CScopeParts,
    s: *mut CScopeSlot,
    g: u32,
    want: *const bool,
    gd_out: *mut CSiftGranuleDesc,
    rec_out: &mut *mut c_char,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(err, || {
            *rec_out =
                crate::scope::store::slot_rt::sift_f2s_slot_granule_cols(p, s, g, want, gd_out)
        })
    }
}
pub(crate) unsafe fn sift_pg_w5b_bridge_lookup<D>(
    p: *mut CScopeParts,
    part_gen: u64,
    out_desc: *mut D,
    part_id_out: &mut u64,
    old_descs: *mut D,
    nold_out: &mut u32,
    new_gens: *mut u64,
    new_sigs: *mut u64,
    nnew_out: &mut u32,
    found_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(err, || {
            *found_out = crate::scope::store::bridge_rt::sift_f2s_bridge_lookup(
                crate::scope::store::bridge_rt::SiftF2sBridgeLookupArgs {
                    rel: (*p).rel,
                    old_gen: part_gen,
                    out_desc: out_desc.cast(),
                    out_part_id: part_id_out,
                    out_old_parts: old_descs.cast(),
                    out_nold: nold_out,
                    out_new_gens: new_gens,
                    out_new_dv_sigs: new_sigs,
                    out_nnew: nnew_out,
                },
            )
        })
    }
}
pub(crate) unsafe fn sift_pg_w5b_bridge_deletes<D, B>(
    p: *mut CScopeParts,
    d: *const D,
    part_id: u64,
    sig: u64,
    dead: *mut B,
    ok_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(err, || {
            *ok_out = crate::scope::store::bridge_rt::sift_f2s_bridge_deletes(
                (*p).rel,
                (*p).snap,
                d.cast(),
                part_id,
                sig,
                dead.cast(),
            )
        })
    }
}
pub(crate) struct SiftPgV3BuildOneArgs<'a0> {
    pub(crate) heap: *mut HostRel,
    pub(crate) rel: *mut HostRel,
    pub(crate) store: *mut sift_pg_table::types::CSiftF2Store,
    pub(crate) base: *const u8,
    pub(crate) mr: *const c_void,
    pub(crate) snap: *mut sift_abi::HostSnap,
    pub(crate) out: *mut CSiftManifestScopeRef,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_pg_v3_build_one(
    SiftPgV3BuildOneArgs {
        heap,
        rel,
        store,
        base,
        mr,
        snap,
        out,
        err,
    }: SiftPgV3BuildOneArgs<'_>,
) -> SiftStatus {
    unsafe {
        host_try_copy(err, || {
            *out = crate::scope::store::build_rt::sift_f2s_build_one(
                heap,
                rel,
                store.cast(),
                base.cast(),
                mr.cast(),
                snap,
            )
        })
    }
}
pub(crate) unsafe fn sift_pg_v3_prebuilt_open(
    rel: *mut HostRel,
    ord: i32,
    old: *mut c_void,
    found_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *found_out = false;
        host_try_copy(err, || {
            *found_out = crate::scope::store::cur_rt::sift_f2s_prebuilt(rel, ord, old.cast())
        })
    }
}
pub(crate) struct SiftPgV3SpecForFlipArgs<'a0> {
    pub(crate) rel: *mut HostRel,
    pub(crate) store: *mut sift_pg_table::types::CSiftF2Store,
    pub(crate) cfg: *mut c_void,
    pub(crate) old: *const c_void,
    pub(crate) snap: *mut sift_abi::HostSnap,
    pub(crate) gen_id: u64,
    pub(crate) spec: *mut sift_abi::handles::SiftAggSpec,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_pg_v3_spec_for_flip(
    SiftPgV3SpecForFlipArgs {
        rel,
        store,
        cfg,
        old,
        snap,
        gen_id,
        spec,
        err,
    }: SiftPgV3SpecForFlipArgs<'_>,
) -> SiftStatus {
    unsafe {
        host_try_copy(err, || {
            crate::scope::store::scope_open_rt::sift_f2s_cfg_rings_of(
                cfg.cast(),
                store.cast(),
                old.cast(),
            );
            crate::scope::store::dims::rt::sift_f2s_dims_of(cfg.cast(), store.cast(), old.cast());
            crate::scope::store::build_rt::sift_f2s_spec_init(
                rel,
                store.cast(),
                cfg.cast(),
                snap,
                gen_id,
                spec.cast(),
            );
        })
    }
}
pub(crate) struct SiftPgV3RefreshWriteArgs<'a0, 'a1, 'a2> {
    pub(crate) rel: *mut HostRel,
    pub(crate) heap: *mut HostRel,
    pub(crate) store: *mut sift_pg_table::types::CSiftF2Store,
    pub(crate) cfg: *mut c_void,
    pub(crate) mr: *const c_void,
    pub(crate) snap: *mut sift_abi::HostSnap,
    pub(crate) old: *mut c_void,
    pub(crate) diff: *const CSiftF2PartDiff,
    pub(crate) ch: *mut c_void,
    pub(crate) pm: *mut SiftScopePairMapC,
    pub(crate) ref_out: &'a0 mut CSiftManifestScopeRef,
    pub(crate) ok_out: &'a1 mut bool,
    pub(crate) err: &'a2 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_pg_v3_refresh_write(
    SiftPgV3RefreshWriteArgs {
        rel,
        heap,
        store,
        cfg,
        mr,
        snap,
        old,
        diff,
        ch,
        pm,
        ref_out,
        ok_out,
        err,
    }: SiftPgV3RefreshWriteArgs<'_, '_, '_>,
) -> SiftStatus {
    unsafe {
        *ok_out = false;
        host_try_copy(err, || {
            let storage = CScopeStorageFull {
                base: rel.cast(),
                summaries: rel.cast(),
                summary_gen: 0,
                build: ptr::null_mut(),
                publication_cost: 0,
            };
            *ok_out = crate::scope::store::refresh::main_rt::sift_f2s_refresh_write(
                crate::scope::store::refresh::main_rt::SiftF2sRefreshWriteArgs {
                    storage: &storage,
                    heap,
                    store: store.cast(),
                    of_old: cfg.cast(),
                    mr: mr.cast(),
                    snap,
                    old: old.cast(),
                    diff: diff.cast(),
                    changed: ch.cast(),
                    pairs: pm,
                    out_ref: ref_out,
                    summary: ptr::null_mut(),
                },
            );
        })
    }
}
pub(crate) struct SiftPgV3LoadPairsArgs<'a0, 'a1> {
    pub(crate) heap: *mut HostRel,
    pub(crate) rel: *mut HostRel,
    pub(crate) cfg: *const c_void,
    pub(crate) snap: *mut sift_abi::HostSnap,
    pub(crate) km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    pub(crate) build_mode: bool,
    pub(crate) out: &'a0 mut *mut SiftScopePairMapC,
    pub(crate) err: &'a1 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_pg_v3_load_pairs(
    SiftPgV3LoadPairsArgs {
        heap,
        rel,
        cfg,
        snap,
        km,
        build_mode,
        out,
        err,
    }: SiftPgV3LoadPairsArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        *out = ptr::null_mut();
        host_try_copy(err, || {
            *out = crate::scope::store::twohop_rt::sift_f2s_load_pairs(
                heap,
                rel,
                cfg.cast(),
                snap,
                km,
                build_mode,
            )
        })
    }
}
