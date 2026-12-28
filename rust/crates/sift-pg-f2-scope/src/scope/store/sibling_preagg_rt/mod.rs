use super::pg_leaf::{
    sift_host_current_mcxt, sift_host_pg_mcxt_delete, sift_pg_mcxt_create, sift_pg_mcxt_switch,
};
use super::sibling_preagg::{
    SiftRsF2bSiblingScopeEligibleArgs, sift_rs_f2b_preagg_measures_to_leaves,
    sift_rs_f2b_sibling_scope_eligible,
};
use super::structs::{CScopeParts, CScopeSlot};
use crate::c::sift_host_free;
use crate::f2::cube::abi::SiftScopeShapeC;
use crate::scope::store::cfg::structs::{CF2Store, CScopeCfgFull};
use crate::scope::store::list::meas_exec::CSiftScopeListMeasures;
use crate::scope::store::over::core::CSiftMeasMask;
use crate::scope::store::pg::sift_pg_rel_nblocks;
use crate::scope::store::pg::{
    sift_pg_w4_pag_cell_size, sift_pg_w4_preagg_candidates, sift_pg_w4_preagg_ensure_ledger,
    sift_pg_w4_preagg_open, sift_pg_w4_preagg_pred_exact,
};
use crate::scope::store::sibling::{
    SiblingMatchInFfi, SiblingMatchOutFfi, SiftRsF2bSiblingCmpCandArgs,
    sift_rs_f2b_sibling_cmp_cand, sift_rs_f2b_sibling_match_cube,
};
use crate::shared::{SiftMeasMaskC, SiftScopeLeafAggC};
use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use core::{ptr, slice};
use sift_abi::col::SIFT_COLT_DATE;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::pg_rs_call;
use sift_pg_base::zero::FromZeros;
mod sibling_cube_fold;
pub(crate) use self::sibling_cube_fold::*;
pub(super) use crate::f2::consts::SIFT_PREAGG_PART;
pub(super) use crate::f2::consts::{
    SEC_PREAGG, SEC_PREAGG_ROLLUP, SIFT_DERIVED_BATCH_CD, SIFT_DERIVED_GRANULE_LINKS,
    SIFT_DERIVED_PART_PARTIALS, SIFT_DERIVED_SRC_PATCHED, SIFT_PREAGG_GRANULE,
};
pub(super) use crate::f2::scope::common::{
    SIFT_F2S_VIEW_NEW, SIFT_SCOPE_DIM_DICT_UNSEEN, SIFT_SCOPE_DIMS_CAP, SIFT_SCOPE_L1_CAP,
    SIFT_SCOPE_MEAS_CAP, SIFT_SDIM_DICT,
};
pub(crate) use sift_pg_f2_storage::storage::preagg::types::SiftPreaggCubeDesc as CPreaggCubeFull;
/// Exact C ABI mirror of `SiftPreaggStored` (7776 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct CPreaggStored {
    index: *mut HostRel,
    _pad0: [u8; 25],
    ledger_link_mode: u8,
    _pad1: [u8; 342],
    granularity: u8,
    _pad2: [u8; 3],
    has_lookup: bool,
    ndims: u8,
    _pad3: [u8; 10],
    derived_bytes: u64,
    nblocks: u32,
    _pad4: u32,
    plan_ncubes: i32,
    _pad5: u32,
    plan_cubes: [CPreaggCubeFull; 48],
    _tail: [u8; 64],
}
pub(crate) use crate::scope::store::abi::CDerivedRecord;
/// Exact C ABI mirror of `SiftPreaggGran` (96 bytes).
pub(super) use crate::shared::CPreaggGran;
pub(crate) use sift_pg_f2_storage::storage::preagg::v2_wire::CPreaggPart;
const _: () = {
    assert!(size_of::<CPreaggCubeFull>() == 152);
    assert!(offset_of!(CPreaggCubeFull, flags) == 3);
    assert!(offset_of!(CPreaggCubeFull, dim_leaf) == 16);
    assert!(offset_of!(CPreaggCubeFull, dim_kind) == 48);
    assert!(offset_of!(CPreaggCubeFull, meas_kind) == 64);
    assert!(offset_of!(CPreaggCubeFull, meas_leaf) == 80);
    assert!(offset_of!(CPreaggCubeFull, bin_meas) == 132);
    assert!(offset_of!(CPreaggCubeFull, bin_cut) == 136);
    assert!(size_of::<CPreaggStored>() == 7776);
    assert!(offset_of!(CPreaggStored, ledger_link_mode) == 33);
    assert!(offset_of!(CPreaggStored, granularity) == 376);
    assert!(offset_of!(CPreaggStored, has_lookup) == 380);
    assert!(offset_of!(CPreaggStored, ndims) == 381);
    assert!(offset_of!(CPreaggStored, derived_bytes) == 392);
    assert!(offset_of!(CPreaggStored, nblocks) == 400);
    assert!(offset_of!(CPreaggStored, plan_ncubes) == 408);
    assert!(offset_of!(CPreaggStored, plan_cubes) == 416);
    assert!(size_of::<CPreaggPart>() == 13512);
    assert!(offset_of!(CPreaggPart, hdr.ncubes) == 14);
    assert!(offset_of!(CPreaggPart, hdr.ngranules) == 16);
    assert!(offset_of!(CPreaggPart, cube) == 40);
    assert!(size_of::<CPreaggGran>() == 96);
    assert!(size_of::<CDerivedRecord>() == 384);
    assert!(offset_of!(CDerivedRecord, link.derived_gen) == 8);
    assert!(offset_of!(CDerivedRecord, part) == 32);
    assert!(offset_of!(CDerivedRecord, granule) == 344);
};
#[repr(C)]
pub(super) struct SiblingPreaggCand {
    stored: CPreaggStored,
    cube: i32,
    member_dim: i32,
    time_dim: i32,
    key_dim: i32,
    map_meas_idx: i32,
    dim_map: [i32; SIFT_SCOPE_DIMS_CAP],
    meas_map: [i32; SIFT_SCOPE_MEAS_CAP],
    meas_from_dim: [i32; SIFT_SCOPE_MEAS_CAP],
}
sift_pg_base::from_zeros!(SiblingPreaggCand);
#[repr(C)]
pub(crate) struct CSiblingPreagg {
    cx: *mut sift_abi::HostMemCtx,
    read_cx: *mut sift_abi::HostMemCtx,
    has_maps: bool,
    map_group_leaf: i32,
    map_key_leaf: i32,
    map_val_leaf: i32,
    map_slot_mask: CSiftMeasMask,
    ncands: i32,
    cands: *mut SiblingPreaggCand,
}
#[inline]
unsafe fn sift_preagg_stored_close(st: *mut CPreaggStored) {
    unsafe { crate::host::sift_preagg_stored_close(st.cast()) }
}
use sift_pg_rel_nblocks as sift_pg_w4_rel_nblocks;
use sift_preagg_stored_close as sift_pg_w4_preagg_close;
#[inline]
pub(super) fn sift_pg_w4_preagg_same_cube(a: &CPreaggCubeFull, b: &CPreaggCubeFull) -> bool {
    unsafe { crate::f2::preagg::v2_join::sift_preagg_same_cube(a, b) }
}
#[inline]
pub(super) unsafe fn sift_pg_w4_view_counts_cells(
    p: *const CScopeParts,
    s: *const CScopeSlot,
) -> bool {
    unsafe { super::absorb::sift_f2s_view_counts_cells(p.cast(), s.cast()) }
}
pub(super) struct MatchCubeArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub(super) cd: &'a0 CPreaggCubeFull,
    pub(super) store: &'a1 CF2Store,
    pub(super) sc: &'a2 CScopeCfgFull,
    pub(super) has_maps: bool,
    pub(super) map_key_leaf: i32,
    pub(super) map_val_leaf: i32,
    pub(super) map_slot_mask: CSiftMeasMask,
    pub(super) cand: &'a3 mut SiblingPreaggCand,
    pub(super) err: &'a4 mut SiftErrBuf,
}
pub(super) unsafe fn match_cube(
    MatchCubeArgs {
        cd,
        store,
        sc,
        has_maps,
        map_key_leaf,
        map_val_leaf,
        map_slot_mask,
        cand,
        err,
    }: MatchCubeArgs<'_, '_, '_, '_, '_>,
) -> Result<bool, SiftStatus> {
    unsafe {
        let cols = (*store.schema).cols;
        let nd = usize::from(sc.shape.ndims).min(SIFT_SCOPE_DIMS_CAP);
        let nm = usize::from(sc.shape.nmeas).min(SIFT_SCOPE_MEAS_CAP);
        let mut dim_leaves = [0i16; SIFT_SCOPE_DIMS_CAP];
        let mut dim_kinds = [0u8; SIFT_SCOPE_DIMS_CAP];
        let mut dim_is_date = [false; SIFT_SCOPE_DIMS_CAP];
        for d in 0..nd {
            dim_leaves[d] = sc.dim_desc[d].leaf;
            dim_kinds[d] = sc.dim_desc[d].kind;
            dim_is_date[d] = { (*cols.add(sc.dim_desc[d].leaf as usize)).r#type } == SIFT_COLT_DATE;
        }
        let mut meas_leaves = [0i16; SIFT_SCOPE_MEAS_CAP];
        for m in 0..nm {
            meas_leaves[m] = sc.meas_leaf[m] as i16;
        }
        let mut map_has_bins = [false; SIFT_SCOPE_MEAS_CAP];
        let mut map_bin_cuts = [[0.0f64; 2]; SIFT_SCOPE_MEAS_CAP];
        let (map_first_slot, nmap_checks) = if has_maps && !sc.map_meas.is_null() {
            let mm = &*sc.map_meas;
            let n = usize::from(mm.n).min(SIFT_SCOPE_MEAS_CAP);
            for i in 0..n {
                map_has_bins[i] = mm.entry[i].has_bins != 0;
                map_bin_cuts[i] = mm.entry[i].bin_cut;
            }
            (mm.entry[0].slot, n as u32)
        } else {
            (0, 0)
        };
        let inp = SiblingMatchInFfi {
            cd_flags: cd.flags,
            cd_ndims: cd.ndims,
            cd_nmeas: cd.nmeasures,
            cd_bin_meas: cd.bin_meas,
            pad0: 0,
            cd_dim_leaf: cd.dim_leaf.as_ptr(),
            cd_dim_kind: cd.dim_kind.as_ptr(),
            cd_meas_leaf: cd.meas_leaf.as_ptr(),
            cd_meas_kind: cd.meas_kind.as_ptr(),
            cd_bin_cut: cd.bin_cut,
            member_leaf: sc.member_leaf,
            time_leaf: sc.time_leaf,
            time_is_date: sc.time_leaf >= 0 && { (*cols.add(sc.time_leaf as usize)).r#type }
                == SIFT_COLT_DATE,
            has_maps,
            map_first_slot,
            map_key_leaf,
            map_val_leaf,
            scope_ndims: sc.shape.ndims,
            scope_nmeas: sc.shape.nmeas,
            dim_leaves: dim_leaves.as_ptr(),
            dim_kinds: dim_kinds.as_ptr(),
            dim_is_date: dim_is_date.as_ptr(),
            meas_leaves: meas_leaves.as_ptr(),
            float_meas: CSiftMeasMask {
                w: sc.shape.float_meas.w,
            },
            map_slot_mask,
            nmap_checks,
            pad1: 0,
            map_has_bins: map_has_bins.as_ptr(),
            map_bin_cuts: map_bin_cuts.as_ptr(),
        };
        let mut out: SiblingMatchOutFfi = FromZeros::new_zeroed();
        crate::check_status(crate::guard::run_ffi(err, || {
            sift_rs_f2b_sibling_match_cube(&inp, &mut out)
        }))?;
        if !out.matched {
            return Ok(false);
        }
        cand.member_dim = out.member_dim;
        cand.time_dim = out.time_dim;
        cand.key_dim = out.key_dim;
        cand.map_meas_idx = out.map_meas_idx;
        cand.dim_map[..nd].copy_from_slice(&out.dim_map[..nd]);
        cand.meas_map[..nm].copy_from_slice(&out.meas_map[..nm]);
        cand.meas_from_dim[..nm].copy_from_slice(&out.meas_from_dim[..nm]);
        Ok(true)
    }
}
pub(crate) unsafe fn sift_f2s_sibling_preagg_open(
    heap: *mut HostRel,
    base: *mut c_void,
    store_ptr: *const CF2Store,
    sc_ptr: *const CScopeCfgFull,
    excl_leaf: i32,
) -> *mut CSiblingPreagg {
    unsafe {
        if heap.is_null() || base.is_null() || store_ptr.is_null() || sc_ptr.is_null() {
            return ptr::null_mut();
        }
        let (store, sc) = (&*store_ptr, &*sc_ptr);
        let nmaps = if !sc.map_meas.is_null() {
            (*sc.map_meas).n
        } else {
            0
        };
        let mut dim_kinds = [0u8; SIFT_SCOPE_DIMS_CAP];
        for d in 0..usize::from(sc.shape.ndims).min(SIFT_SCOPE_DIMS_CAP) {
            dim_kinds[d] = sc.dim_desc[d].kind;
        }
        let mut map_val_leaves = [0u16; SIFT_SCOPE_MEAS_CAP];
        let mut map_key_leaves = [0u16; SIFT_SCOPE_MEAS_CAP];
        let mut map_slots = [0u16; SIFT_SCOPE_MEAS_CAP];
        for i in 0..usize::from(nmaps).min(SIFT_SCOPE_MEAS_CAP) {
            let e = &(*sc.map_meas).entry[i];
            map_val_leaves[i] = e.val_leaf;
            map_key_leaves[i] = e.key_leaf;
            map_slots[i] = e.slot;
        }
        let ncols = store.ncols.max(0) as usize;
        let cols = (*store.schema).cols;
        let col_parents: Vec<i32> = (0..ncols)
            .map(|c| i32::from((*cols.add(c)).parent))
            .collect();
        let nlist = if !sc.list_meas.is_null() {
            (*sc.list_meas.cast::<CSiftScopeListMeasures>()).n
        } else {
            0
        };
        let (mut has_maps, mut map_group_leaf, mut map_key_leaf, mut map_val_leaf) =
            (false, -1, -1, -1);
        let mut map_slot_mask_c = SiftMeasMaskC { w: [0, 0] };
        if !(sift_rs_f2b_sibling_scope_eligible(SiftRsF2bSiblingScopeEligibleArgs {
            excl_leaf,
            has_mem: !sc.mem.is_null(),
            ndsets: sc.shape.ndsets,
            nlist_meas: nlist,
            path_meas: SiftMeasMaskC { w: sc.path_meas.w },
            bin_meas: sc.shape.bin_meas,
            scope_nmeas: sc.shape.nmeas,
            dim_kinds: dim_kinds.as_ptr(),
            ndims: sc.shape.ndims,
            ncols: store.ncols,
            col_parents: opt_slice(
                if col_parents.is_empty() {
                    ptr::null()
                } else {
                    col_parents.as_ptr()
                },
                store.ncols.max(0) as usize,
            ),
            map_val_leaves: map_val_leaves.as_ptr(),
            map_key_leaves: map_key_leaves.as_ptr(),
            map_slots: map_slots.as_ptr(),
            nmaps,
            has_maps_out: &mut has_maps,
            map_group_out: &mut map_group_leaf,
            map_key_out: &mut map_key_leaf,
            map_val_out: &mut map_val_leaf,
            map_mask_out: &mut map_slot_mask_c,
        })) {
            return ptr::null_mut();
        }
        let map_slot_mask = CSiftMeasMask {
            w: map_slot_mask_c.w,
        };
        let (mut oids, mut n_oids) = (ptr::null_mut::<u32>(), 0i32);
        pg_rs_call(base.cast(), |eb| {
            sift_pg_w4_preagg_candidates(heap, &mut oids, &mut n_oids, eb)
        });
        if n_oids <= 0 || oids.is_null() {
            return ptr::null_mut();
        }
        let base_nblocks = sift_pg_w4_rel_nblocks(base.cast());
        let mut sp_out: *mut CSiblingPreagg = ptr::null_mut();
        {
            let parent_cx = sift_host_current_mcxt();
            pg_rs_call(base.cast(), |eb| {
                let mut cx = ptr::null_mut();
                let rs = sift_pg_mcxt_create(
                    parent_cx,
                    c"sift scope sibling preagg".as_ptr(),
                    false,
                    &mut cx,
                    eb,
                );
                if rs != SiftStatus::Ok {
                    sift_host_free(oids);
                    return rs;
                }
                let old = sift_pg_mcxt_switch(cx);
                let sp_raw = crate::f2::scope::store::common::host_alloc_cur(
                    size_of::<CSiblingPreagg>(),
                    true,
                    eb,
                );
                let cands_raw = crate::f2::scope::store::common::host_alloc_cur(
                    (n_oids as usize) * size_of::<SiblingPreaggCand>(),
                    true,
                    eb,
                );
                if sp_raw.is_null() || cands_raw.is_null() {
                    let _ = sift_pg_mcxt_switch(old);
                    sift_host_free(oids);
                    let _ = sift_host_pg_mcxt_delete(cx, eb);
                    return SiftStatus::ErrOom;
                }
                let sp = &mut *sp_raw.cast::<CSiblingPreagg>();
                sp.cx = cx;
                sp.has_maps = has_maps;
                sp.map_group_leaf = map_group_leaf;
                sp.map_key_leaf = map_key_leaf;
                sp.map_val_leaf = map_val_leaf;
                sp.map_slot_mask = map_slot_mask;
                sp.cands = cands_raw.cast();
                let status = (|| -> SiftStatus {
                    for &oid in opt_slice(oids, n_oids as usize) {
                        let mut cand: SiblingPreaggCand = FromZeros::new_zeroed();
                        let mut opened = false;
                        crate::try_status!(sift_pg_w4_preagg_open(
                            &mut cand.stored,
                            heap,
                            base,
                            oid,
                            sc.predicate,
                            map_group_leaf,
                            &mut opened,
                            eb,
                        ));
                        if !opened {
                            continue;
                        }
                        let mut pred_ok = false;
                        let bad_shape = cand.stored.has_lookup
                            || (base_nblocks > 0 && cand.stored.nblocks >= base_nblocks)
                            || (cand.stored.granularity != SIFT_PREAGG_PART as u8
                                && cand.stored.granularity != SIFT_PREAGG_GRANULE as u8);
                        if !bad_shape {
                            let rs = sift_pg_w4_preagg_pred_exact(
                                cand.stored.index.cast(),
                                sc.predicate,
                                &mut pred_ok,
                                eb,
                            );
                            if rs != SiftStatus::Ok {
                                sift_pg_w4_preagg_close(&mut cand.stored);
                                return rs;
                            }
                        }
                        if bad_shape || !pred_ok {
                            sift_pg_w4_preagg_close(&mut cand.stored);
                            continue;
                        }
                        let mut matched_cube = -1i32;
                        for k in 0..cand.stored.plan_ncubes.max(0) as usize {
                            let cd = cand.stored.plan_cubes[k];
                            match match_cube(MatchCubeArgs {
                                cd: &cd,
                                store,
                                sc,
                                has_maps,
                                map_key_leaf,
                                map_val_leaf,
                                map_slot_mask,
                                cand: &mut cand,
                                err: eb,
                            }) {
                                Ok(true) => {
                                    matched_cube = k as i32;
                                    break;
                                }
                                Ok(false) => {}
                                Err(st) => {
                                    sift_pg_w4_preagg_close(&mut cand.stored);
                                    return st;
                                }
                            }
                        }
                        let mut ledger_ok = false;
                        if matched_cube >= 0 {
                            let rs = sift_pg_w4_preagg_ensure_ledger(
                                &mut cand.stored,
                                &mut ledger_ok,
                                eb,
                            );
                            if rs != SiftStatus::Ok {
                                sift_pg_w4_preagg_close(&mut cand.stored);
                                return rs;
                            }
                        }
                        if matched_cube < 0 || !ledger_ok {
                            sift_pg_w4_preagg_close(&mut cand.stored);
                            continue;
                        }
                        cand.cube = matched_cube;
                        *sp.cands.add(sp.ncands as usize) = cand;
                        sp.ncands += 1;
                    }
                    SiftStatus::Ok
                })();
                sift_host_free(oids);
                if status != SiftStatus::Ok {
                    let _ = sift_pg_mcxt_switch(old);
                    sift_f2s_sibling_preagg_close(sp_raw.cast());
                    return status;
                }
                if sp.ncands == 0 {
                    let _ = sift_pg_mcxt_switch(old);
                    let _ = sift_host_pg_mcxt_delete(cx, eb);
                    return SiftStatus::Ok;
                }
                if sp.ncands > 1 {
                    let sl = slice::from_raw_parts_mut(sp.cands, sp.ncands as usize);
                    sift_host::sort::sort_by(&mut sl[..], &mut |x, y| {
                        let c = sift_rs_f2b_sibling_cmp_cand(SiftRsF2bSiblingCmpCandArgs {
                            a_gran: x.stored.granularity,
                            a_bytes: x.stored.derived_bytes,
                            a_nblocks: x.stored.nblocks,
                            a_ndims: u32::from(x.stored.ndims),
                            b_gran: y.stored.granularity,
                            b_bytes: y.stored.derived_bytes,
                            b_nblocks: y.stored.nblocks,
                            b_ndims: u32::from(y.stored.ndims),
                        });
                        c.cmp(&0)
                    });
                }
                let rs = sift_pg_mcxt_create(
                    cx,
                    c"sift scope sibling preagg read".as_ptr(),
                    false,
                    &mut sp.read_cx,
                    eb,
                );
                let _ = sift_pg_mcxt_switch(old);
                if rs != SiftStatus::Ok {
                    sift_f2s_sibling_preagg_close(sp_raw.cast());
                    return rs;
                }
                sp_out = sp_raw.cast();
                SiftStatus::Ok
            });
        }
        sp_out
    }
}
pub(crate) unsafe fn sift_f2s_sibling_preagg_close(sp_ptr: *mut CSiblingPreagg) {
    unsafe {
        if sp_ptr.is_null() {
            return;
        }
        let sp = &mut *sp_ptr;
        for i in 0..sp.ncands.max(0) as usize {
            sift_pg_w4_preagg_close(&mut (*sp.cands.add(i)).stored);
        }
        let cx = sp.cx;
        pg_global::call(|eb| sift_host_pg_mcxt_delete(cx, eb));
    }
}
pub(crate) unsafe fn sift_f2s_preagg_measures_to_leaves(
    cd: &CPreaggCubeFull,
    grp: *const u8,
    meas_map: *const i32,
    shape: *const SiftScopeShapeC,
    extra_zflags: u8,
    leaves: *mut SiftScopeLeafAggC,
) {
    unsafe {
        let sh = &*shape;
        let csz = sift_pg_w4_pag_cell_size(cd);
        pg_global::result(|| {
            sift_rs_f2b_preagg_measures_to_leaves(
                opt_slice(grp, csz as usize),
                meas_map,
                sh.nmeas,
                sh.float_meas,
                extra_zflags,
                leaves,
            )
        });
    }
}
