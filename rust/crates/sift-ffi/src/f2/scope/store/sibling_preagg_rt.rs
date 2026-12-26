//! Pure-Rust sibling `sift_preagg` discovery & per-part cube folding runtime
//! (replaces 100% of `src/col/f2/scope/sibling_preagg.c`).

#![allow(unused_imports)]
#![allow(private_interfaces)]

use super::pg_host::{
    sift_pg_rel_nblocks, sift_pg_w4_derived_granule_span, sift_pg_w4_derived_is_slice,
    sift_pg_w4_derived_payload_slot, sift_pg_w4_pag_cell_size, sift_pg_w4_preagg_candidates,
    sift_pg_w4_preagg_dv_current, sift_pg_w4_preagg_ensure_ledger, sift_pg_w4_preagg_gran_read,
    sift_pg_w4_preagg_gran_rec, sift_pg_w4_preagg_open, sift_pg_w4_preagg_open_part_sec,
    sift_pg_w4_preagg_pred_exact, sift_pg_w4_preagg_stored_part,
};
use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use core::ptr;
use core::slice;

use sift_abi::col::SIFT_COLT_DATE;
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::{sift_host_alloc, sift_host_free};
use crate::f2::cube::abi::{SiftScopePreaggCellC, SiftScopeShapeC};
use crate::f2_storage::cube::{SiftMeasMaskC, SiftScopeLeafAggC};
use crate::f2d_storage_ffi::abi_structs::CSiftPartDesc;
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::INVALID_BLOCK_NUMBER;
use super::cfg_structs::{
    CF2Store, CPartDict, CScopeCfgFull, sift_pg_part_dict_load, sift_pg_slot_leaf_exact,
    sift_pg_slot_phys_direct,
};
use super::delta_rt::{sift_host_pg_mcxt_reset, sift_pg_over_slot_part};
use super::dims_decode_rt::sift_f2s_dim_canon_str;
use super::list_lineage::sift_rs_f2b_preagg_step_gran;
use super::list_meas_exec::CSiftScopeListMeasures;
use super::over_core::CSiftMeasMask;
use super::pg_leaf::{
    sift_host_current_mcxt, sift_host_pg_mcxt_delete, sift_pg_mcxt_create, sift_pg_mcxt_switch,
};
use super::query_rt::sift_pg_over_slot_of;
use super::sibling_preagg::{
    PreaggGranWireFfi, sift_rs_f2b_preagg_decode_gran, sift_rs_f2b_preagg_measures_to_leaves,
    sift_rs_f2b_sibling_scope_eligible,
};
use super::state_extra::{
    SiblingMatchInFfi, SiblingMatchOutFfi, sift_rs_f2b_sibling_cmp_cand,
    sift_rs_f2b_sibling_match_cube,
};
use super::structs::{CScopeParts, CScopeSlot};

#[allow(unused_imports)]
#[path = "sibling_preagg_rt_b.rs"]
mod b;
#[allow(unused_imports)]
pub use self::b::*;

pub(super) use crate::f2::scope::common::SIFT_F2S_VIEW_NEW;
pub(super) use crate::f2::scope::common::SIFT_SCOPE_DIM_DICT_UNSEEN;
pub(super) use crate::f2::scope::common::SIFT_SCOPE_DIMS_CAP;
pub(super) use crate::f2::scope::common::SIFT_SCOPE_L1_CAP;
pub(super) use crate::f2::scope::common::SIFT_SCOPE_MEAS_CAP;
pub(super) use crate::f2::scope::common::SIFT_SDIM_DICT;
pub(super) const SIFT_PREAGG_PART: u8 = 0;
pub(super) const SIFT_PREAGG_GRANULE: u8 = 1;
#[allow(unused_imports)]
pub(super) use crate::f2::consts::SEC_PREAGG;
#[allow(unused_imports)]
pub(super) use crate::f2::consts::SEC_PREAGG_ROLLUP;
#[allow(unused_imports)]
pub(super) use crate::f2::consts::SIFT_DERIVED_BATCH_CD;
#[allow(unused_imports)]
pub(super) use crate::f2::consts::SIFT_DERIVED_GRANULE_LINKS;
#[allow(unused_imports)]
pub(super) use crate::f2::consts::SIFT_DERIVED_PART_PARTIALS;
#[allow(unused_imports)]
pub(super) use crate::f2::consts::SIFT_DERIVED_SRC_PATCHED;

/// Exact C ABI mirror of `SiftPreaggCubeDesc` (152 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CPreaggCubeFull {
    pub ndims: u8,
    pub nmeasures: u8,
    pub _pad0: u8,
    pub flags: u8,
    pub _pad1: [u8; 12],
    pub dim_leaf: [u16; 16],
    pub dim_kind: [u8; 16],
    pub meas_kind: [u8; 16],
    pub meas_leaf: [u16; 16],
    pub _pad2: [u8; 20],
    pub bin_meas: u8,
    pub _pad3: [u8; 3],
    pub bin_cut: [f64; 2],
}

/// Exact C ABI mirror of `SiftPreaggStored` (7776 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct CPreaggStored {
    index: *mut c_void,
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

/// Exact C ABI mirror of `SiftPreaggPart` (13512 bytes).
#[repr(C)]
pub(crate) struct CPreaggPart {
    pub _pad0: [u8; 14],
    pub ncubes: u16,
    pub ngranules: u32,
    pub _pad1: [u8; 20],
    pub cube: [CPreaggCubeFull; 48],
    pub _tail: [u8; 6176],
}

/// Exact C ABI mirror of `SiftPreaggGran` (96 bytes).
#[allow(unused_imports)]
pub(super) use crate::f2::storage::preagg::v2_wire::CPreaggGran;

/// Exact C ABI mirror of `SiftDerivedRecord` (384 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
pub struct CDerivedRecord {
    pub _link0: u64,
    pub derived_gen: u64,
    pub src_dv_gen: u64,
    pub src_ndead: u32,
    pub link_flags: u32,
    pub part: CSiftPartDesc,
    pub granule: u32,
    pub _tail: [u8; 36],
}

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
    assert!(offset_of!(CPreaggPart, ncubes) == 14);
    assert!(offset_of!(CPreaggPart, ngranules) == 16);
    assert!(offset_of!(CPreaggPart, cube) == 40);
    assert!(size_of::<CPreaggGran>() == 96);
    assert!(size_of::<CDerivedRecord>() == 384);
    assert!(offset_of!(CDerivedRecord, derived_gen) == 8);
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

#[repr(C)]
pub(crate) struct CSiblingPreagg {
    cx: *mut c_void,
    read_cx: *mut c_void,
    has_maps: bool,
    map_group_leaf: i32,
    map_key_leaf: i32,
    map_val_leaf: i32,
    map_slot_mask: CSiftMeasMask,
    ncands: i32,
    cands: *mut SiblingPreaggCand,
}

#[allow(dead_code)]
#[inline]
unsafe fn sift_preagg_stored_close(st: *mut CPreaggStored) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe {
        crate::f2e_f2agg_ffi::preagg_core_ffi::source_ledger::sift_preagg_stored_close(st.cast())
    }
}

use sift_pg_rel_nblocks as sift_pg_w4_rel_nblocks;
use sift_preagg_stored_close as sift_pg_w4_preagg_close;

#[inline]
pub(super) unsafe fn sift_pg_w4_preagg_same_cube(
    a: *const CPreaggCubeFull,
    b: *const CPreaggCubeFull,
) -> bool {
    unsafe { crate::f2::preagg::v2_join::sift_preagg_same_cube(a.cast(), b.cast()) }
}

#[inline]
pub(super) unsafe fn sift_pg_w4_view_counts_cells(
    p: *const CScopeParts,
    s: *const CScopeSlot,
) -> bool {
    unsafe { super::absorb::sift_f2s_view_counts_cells(p.cast(), s.cast()) }
}

pub(super) unsafe fn match_cube(
    cd: &CPreaggCubeFull,
    store: &CF2Store,
    sc: &CScopeCfgFull,
    has_maps: bool,
    map_key_leaf: i32,
    map_val_leaf: i32,
    map_slot_mask: CSiftMeasMask,
    cand: &mut SiblingPreaggCand,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let cols = unsafe { (*store.schema).cols };
    let nd = usize::from(sc.shape.ndims).min(SIFT_SCOPE_DIMS_CAP);
    let nm = usize::from(sc.shape.nmeas).min(SIFT_SCOPE_MEAS_CAP);
    let mut dim_leaves = [0i16; SIFT_SCOPE_DIMS_CAP];
    let mut dim_kinds = [0u8; SIFT_SCOPE_DIMS_CAP];
    let mut dim_is_date = [false; SIFT_SCOPE_DIMS_CAP];
    for d in 0..nd {
        dim_leaves[d] = sc.dim_desc[d].leaf;
        dim_kinds[d] = sc.dim_desc[d].kind;
        dim_is_date[d] =
            unsafe { (*cols.add(sc.dim_desc[d].leaf as usize)).col_type } == SIFT_COLT_DATE;
    }
    let mut meas_leaves = [0i16; SIFT_SCOPE_MEAS_CAP];
    for m in 0..nm {
        meas_leaves[m] = sc.meas_leaf[m] as i16;
    }
    let mut map_has_bins = [false; SIFT_SCOPE_MEAS_CAP];
    let mut map_bin_cuts = [[0.0f64; 2]; SIFT_SCOPE_MEAS_CAP];
    let (map_first_slot, nmap_checks) = if has_maps && !sc.map_meas.is_null() {
        let mm = unsafe { &*sc.map_meas };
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
        time_is_date: sc.time_leaf >= 0
            && unsafe { (*cols.add(sc.time_leaf as usize)).col_type } == SIFT_COLT_DATE,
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
    let mut out: SiblingMatchOutFfi = unsafe { core::mem::zeroed() };
    let rs = unsafe { sift_rs_f2b_sibling_match_cube(&inp, &mut out, err) };
    if rs != SiftStatus::Ok {
        return Err(rs);
    }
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

/// Replaces `sift_f2s_sibling_preagg_open` (`src/col/f2/scope/sibling_preagg.c`).
pub(crate) unsafe fn sift_f2s_sibling_preagg_open(
    heap: *mut c_void,
    base: *mut c_void,
    store_ptr: *const CF2Store,
    sc_ptr: *const CScopeCfgFull,
    excl_leaf: i32,
) -> *mut CSiblingPreagg {
    if heap.is_null() || base.is_null() || store_ptr.is_null() || sc_ptr.is_null() {
        return ptr::null_mut();
    }
    let store = unsafe { &*store_ptr };
    let sc = unsafe { &*sc_ptr };
    let nmaps = if !sc.map_meas.is_null() {
        unsafe { (*sc.map_meas).n }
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
        let e = unsafe { &(*sc.map_meas).entry[i] };
        map_val_leaves[i] = e.val_leaf;
        map_key_leaves[i] = e.key_leaf;
        map_slots[i] = e.slot;
    }
    let ncols = store.ncols.max(0) as usize;
    let cols = unsafe { (*store.schema).cols };
    let col_parents: Vec<i32> = (0..ncols)
        .map(|c| i32::from(unsafe { (*cols.add(c)).parent }))
        .collect();
    let nlist = if !sc.list_meas.is_null() {
        unsafe { (*sc.list_meas.cast::<CSiftScopeListMeasures>()).n }
    } else {
        0
    };
    let (mut has_maps, mut map_group_leaf, mut map_key_leaf, mut map_val_leaf) =
        (false, -1, -1, -1);
    let mut map_slot_mask_c = SiftMeasMaskC { w: [0, 0] };
    if !unsafe {
        sift_rs_f2b_sibling_scope_eligible(
            excl_leaf,
            !sc.mem.is_null(),
            sc.shape.ndsets,
            nlist,
            SiftMeasMaskC { w: sc.path_meas.w },
            sc.shape.bin_meas,
            sc.shape.nmeas,
            dim_kinds.as_ptr(),
            sc.shape.ndims,
            store.ncols,
            if col_parents.is_empty() {
                ptr::null()
            } else {
                col_parents.as_ptr()
            },
            map_val_leaves.as_ptr(),
            map_key_leaves.as_ptr(),
            map_slots.as_ptr(),
            nmaps,
            &mut has_maps,
            &mut map_group_leaf,
            &mut map_key_leaf,
            &mut map_val_leaf,
            &mut map_slot_mask_c,
        )
    } {
        return ptr::null_mut();
    }
    let map_slot_mask = CSiftMeasMask {
        w: map_slot_mask_c.w,
    };
    let (mut oids, mut n_oids) = (ptr::null_mut::<u32>(), 0i32);
    unsafe {
        pg_rs_call(base, |eb| {
            sift_pg_w4_preagg_candidates(heap, &mut oids, &mut n_oids, eb)
        });
    }
    if n_oids <= 0 || oids.is_null() {
        return ptr::null_mut();
    }
    let base_nblocks = unsafe { sift_pg_w4_rel_nblocks(base) };
    let mut sp_out: *mut CSiblingPreagg = ptr::null_mut();
    unsafe {
        let parent_cx = sift_host_current_mcxt();
        pg_rs_call(base, |eb| {
            let mut cx: *mut c_void = ptr::null_mut();
            let rs = sift_pg_mcxt_create(
                parent_cx.cast(),
                c"sift scope sibling preagg".as_ptr(),
                false,
                &mut cx,
                eb,
            );
            if rs != SiftStatus::Ok {
                sift_host_free(oids.cast());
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
                sift_host_free(oids.cast());
                let _ = sift_host_pg_mcxt_delete(cx.cast(), eb);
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
                for i in 0..n_oids as usize {
                    let oid = *oids.add(i);
                    let mut cand: SiblingPreaggCand = core::mem::zeroed();
                    let mut opened = false;
                    let rs = sift_pg_w4_preagg_open(
                        &mut cand.stored,
                        heap,
                        base,
                        oid,
                        sc.predicate,
                        map_group_leaf,
                        &mut opened,
                        eb,
                    );
                    if rs != SiftStatus::Ok {
                        return rs;
                    }
                    if !opened {
                        continue;
                    }
                    let mut pred_ok = false;
                    let bad_shape = cand.stored.has_lookup
                        || (base_nblocks > 0 && cand.stored.nblocks >= base_nblocks)
                        || (cand.stored.granularity != SIFT_PREAGG_PART
                            && cand.stored.granularity != SIFT_PREAGG_GRANULE);
                    if !bad_shape {
                        let rs = sift_pg_w4_preagg_pred_exact(
                            cand.stored.index,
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
                        match match_cube(
                            &cd,
                            store,
                            sc,
                            has_maps,
                            map_key_leaf,
                            map_val_leaf,
                            map_slot_mask,
                            &mut cand,
                            eb,
                        ) {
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
                        let rs =
                            sift_pg_w4_preagg_ensure_ledger(&mut cand.stored, &mut ledger_ok, eb);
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
            sift_host_free(oids.cast());
            if status != SiftStatus::Ok {
                let _ = sift_pg_mcxt_switch(old);
                sift_f2s_sibling_preagg_close(sp_raw.cast());
                return status;
            }
            if sp.ncands == 0 {
                let _ = sift_pg_mcxt_switch(old);
                let _ = sift_host_pg_mcxt_delete(cx.cast(), eb);
                return SiftStatus::Ok;
            }
            if sp.ncands > 1 {
                let sl = slice::from_raw_parts_mut(sp.cands, sp.ncands as usize);
                sl.sort_by(|x, y| {
                    let c = sift_rs_f2b_sibling_cmp_cand(
                        x.stored.granularity,
                        x.stored.derived_bytes,
                        x.stored.nblocks,
                        u32::from(x.stored.ndims),
                        y.stored.granularity,
                        y.stored.derived_bytes,
                        y.stored.nblocks,
                        u32::from(y.stored.ndims),
                    );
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

/// Replaces `sift_f2s_sibling_preagg_close` (`src/col/f2/scope/sibling_preagg.c`).
pub(crate) unsafe extern "C" fn sift_f2s_sibling_preagg_close(sp_ptr: *mut CSiblingPreagg) {
    if sp_ptr.is_null() {
        return;
    }
    let sp = unsafe { &mut *sp_ptr };
    for i in 0..sp.ncands.max(0) as usize {
        unsafe { sift_pg_w4_preagg_close(&mut (*sp.cands.add(i)).stored) };
    }
    let cx = sp.cx;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_host_pg_mcxt_delete(cx.cast(), eb)
        });
    }
}

/// Replaces `sift_f2s_preagg_measures_to_leaves` (`src/col/f2/scope/sibling_preagg.c`).
pub(crate) unsafe fn sift_f2s_preagg_measures_to_leaves(
    cd: *const CPreaggCubeFull,
    grp: *const u8,
    meas_map: *const i32,
    shape: *const SiftScopeShapeC,
    extra_zflags: u8,
    leaves: *mut SiftScopeLeafAggC,
) {
    let sh = unsafe { &*shape };
    let csz = unsafe { sift_pg_w4_pag_cell_size(cd) };
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_preagg_measures_to_leaves(
                grp,
                csz,
                meas_map,
                sh.nmeas,
                sh.float_meas,
                extra_zflags,
                leaves,
                eb,
            )
        });
    }
}
