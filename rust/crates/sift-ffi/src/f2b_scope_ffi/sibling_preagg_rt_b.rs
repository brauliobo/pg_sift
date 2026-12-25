//! Pure-Rust sibling `sift_preagg` discovery & per-part cube folding runtime
//! (replaces 100% of `src/col/f2/scope/sibling_preagg.c`).

#![allow(unused_imports)]
#![allow(private_interfaces)]

use super::super::pg_host::{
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
use crate::f2_storage::cube::{SiftMeasMaskC, SiftScopeLeafAggC};
use crate::f2a_cube_ffi::abi::{SiftScopePreaggCellC, SiftScopeShapeC};
use crate::f2d_storage_ffi::abi_structs::CSiftPartDesc;
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::super::INVALID_BLOCK_NUMBER;
use super::super::cfg_structs::{
    CF2Store, CPartDict, CScopeCfgFull, sift_pg_part_dict_load, sift_pg_slot_leaf_exact,
    sift_pg_slot_phys_direct,
};
use super::super::delta_rt::{sift_host_pg_mcxt_reset, sift_pg_over_slot_part};
use super::super::dims_decode_rt::sift_f2s_dim_canon_str;
use super::super::list_lineage_ffi::sift_rs_f2b_preagg_step_gran;
use super::super::list_meas_exec_ffi::CSiftScopeListMeasures;
use super::super::over_core::CSiftMeasMask;
use super::super::pg_leaf::{
    sift_host_current_mcxt, sift_host_pg_mcxt_delete, sift_pg_mcxt_create, sift_pg_mcxt_switch,
};
use super::super::query_rt::sift_pg_over_slot_of;
use super::super::scope_state_extra_ffi::{
    SiblingMatchInFfi, SiblingMatchOutFfi, sift_rs_f2b_sibling_cmp_cand,
    sift_rs_f2b_sibling_match_cube,
};
use super::super::scope_structs::{CScopeParts, CScopeSlot};
use super::super::sibling_preagg_ffi::{
    PreaggGranWireFfi, sift_rs_f2b_preagg_decode_gran, sift_rs_f2b_preagg_measures_to_leaves,
    sift_rs_f2b_sibling_scope_eligible,
};

#[allow(unused_imports)]
use super::*;

pub(super) unsafe fn leaf_direct_exact(
    p: *mut CScopeParts,
    s: *mut CScopeSlot,
    leaf: i32,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut ph = -1i32;
    let rs = unsafe { sift_pg_slot_phys_direct(p.cast(), s.cast(), leaf, false, &mut ph, err) };
    if rs != SiftStatus::Ok {
        return Err(rs);
    }
    if ph != leaf {
        return Ok(false);
    }
    let mut ex = false;
    let rs = unsafe { sift_pg_slot_leaf_exact(p.cast(), s.cast(), leaf, &mut ex, err) };
    if rs != SiftStatus::Ok {
        Err(rs)
    } else {
        Ok(ex)
    }
}

pub(super) unsafe fn slot_leaves_direct_exact(
    p: *mut CScopeParts,
    s: *mut CScopeSlot,
    sp: &CSiblingPreagg,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let sc = unsafe { &*(*p).sc.cast::<CScopeCfgFull>() };
    if !unsafe { leaf_direct_exact(p, s, sc.member_leaf, err)? } {
        return Ok(false);
    }
    if sc.time_leaf >= 0 && !unsafe { leaf_direct_exact(p, s, sc.time_leaf, err)? } {
        return Ok(false);
    }
    for d in 0..usize::from(sc.shape.ndims).min(SIFT_SCOPE_DIMS_CAP) {
        if !unsafe { leaf_direct_exact(p, s, i32::from(sc.dim_desc[d].leaf), err)? } {
            return Ok(false);
        }
    }
    for m in 0..usize::from(sc.shape.nmeas).min(SIFT_SCOPE_MEAS_CAP) {
        if !unsafe { leaf_direct_exact(p, s, sc.meas_leaf[m], err)? } {
            return Ok(false);
        }
    }
    if sp.has_maps {
        if !unsafe { leaf_direct_exact(p, s, sp.map_group_leaf, err)? }
            || !unsafe { leaf_direct_exact(p, s, sp.map_key_leaf, err)? }
        {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(super) struct PreaggDimMaps {
    code: [Vec<i64>; SIFT_SCOPE_DIMS_CAP],
    key_to_slot: Vec<i16>,
}

pub(super) unsafe fn load_dim_maps(
    p: *mut CScopeParts,
    s: *mut CScopeSlot,
    sp: &CSiblingPreagg,
    index: *mut c_void,
    ppart: *mut c_void,
    cd: &CPreaggCubeFull,
    cand: &SiblingPreaggCand,
    err: *mut SiftErrBuf,
) -> Result<Option<PreaggDimMaps>, SiftStatus> {
    let sc = unsafe { &*(*p).sc.cast::<CScopeCfgFull>() };
    let mut dm = PreaggDimMaps {
        code: core::array::from_fn(|_| Vec::new()),
        key_to_slot: Vec::new(),
    };
    let mut base_part: *mut c_void = ptr::null_mut();
    for d in 0..usize::from(sc.shape.ndims).min(SIFT_SCOPE_DIMS_CAP) {
        if sc.dim_desc[d].kind != SIFT_SDIM_DICT {
            continue;
        }
        let leaf = i32::from(cd.dim_leaf[cand.dim_map[d] as usize]);
        let mut dict: *const CPartDict = ptr::null();
        let rs = unsafe { sift_pg_part_dict_load(index, ppart, leaf, &mut dict, err) };
        if rs != SiftStatus::Ok {
            return Err(rs);
        }
        if dict.is_null() {
            if base_part.is_null() {
                let rs = unsafe { sift_pg_over_slot_part(p.cast(), s.cast(), &mut base_part, err) };
                if rs != SiftStatus::Ok {
                    return Err(rs);
                }
            }
            let rs = unsafe { sift_pg_part_dict_load((*p).rel, base_part, leaf, &mut dict, err) };
            if rs != SiftStatus::Ok {
                return Err(rs);
            }
        }
        if dict.is_null() {
            return Ok(None);
        }
        let dr = unsafe { &*dict };
        dm.code[d].reserve(dr.n as usize);
        for c in 0..dr.n as usize {
            let o0 = unsafe { *dr.off.add(c) };
            let o1 = unsafe { *dr.off.add(c + 1) };
            let canon = unsafe { sift_f2s_dim_canon_str(p, dr.bytes.add(o0 as usize), o1 - o0) };
            dm.code[d].push(if canon >= 0 {
                canon
            } else {
                SIFT_SCOPE_DIM_DICT_UNSEEN
            });
        }
    }
    if sp.has_maps {
        let mut kdict: *const CPartDict = ptr::null();
        let rs = unsafe { sift_pg_part_dict_load(index, ppart, sp.map_key_leaf, &mut kdict, err) };
        if rs != SiftStatus::Ok {
            return Err(rs);
        }
        if kdict.is_null() {
            if base_part.is_null() {
                let rs = unsafe { sift_pg_over_slot_part(p.cast(), s.cast(), &mut base_part, err) };
                if rs != SiftStatus::Ok {
                    return Err(rs);
                }
            }
            let rs = unsafe {
                sift_pg_part_dict_load((*p).rel, base_part, sp.map_key_leaf, &mut kdict, err)
            };
            if rs != SiftStatus::Ok {
                return Err(rs);
            }
        }
        if kdict.is_null() {
            return Ok(None);
        }
        let kd = unsafe { &*kdict };
        let mm = unsafe { &*sc.map_meas };
        dm.key_to_slot.reserve(kd.n as usize);
        for c in 0..kd.n as usize {
            let o0 = unsafe { *kd.off.add(c) };
            let o1 = unsafe { *kd.off.add(c + 1) };
            let ks = unsafe {
                slice::from_raw_parts(kd.bytes.add(o0 as usize).cast::<u8>(), (o1 - o0) as usize)
            };
            let mut slot = -1i16;
            for mi in 0..usize::from(mm.n).min(SIFT_SCOPE_MEAS_CAP) {
                let e = &mm.entry[mi];
                let klen = e.key.iter().position(|&b| b == 0).unwrap_or(e.key.len());
                let eb = unsafe { slice::from_raw_parts(e.key.as_ptr().cast::<u8>(), klen) };
                if eb == ks {
                    slot = e.slot as i16;
                    break;
                }
            }
            dm.key_to_slot.push(slot);
        }
    }
    Ok(Some(dm))
}

#[derive(Copy, Clone)]
pub(super) struct PreaggRecSpan {
    rec: CDerivedRecord,
    phys_g0: u32,
    ngrans: u32,
}

pub(super) unsafe fn collect_part_records(
    stored: &mut CPreaggStored,
    desc: &CSiftPartDesc,
    phys_lo: u32,
    phys_hi: u32,
    whole_part: bool,
    recs: &mut Vec<PreaggRecSpan>,
    preagg_bytes_out: &mut u64,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    recs.clear();
    if stored.has_lookup || (!whole_part && stored.granularity != SIFT_PREAGG_GRANULE) {
        return Ok(false);
    }
    if stored.ledger_link_mode != SIFT_DERIVED_GRANULE_LINKS {
        if !whole_part {
            return Ok(false);
        }
        let mut rec_p: *const CDerivedRecord = ptr::null();
        let rs = unsafe { sift_pg_w4_preagg_stored_part(stored, desc, &mut rec_p, err) };
        if rs != SiftStatus::Ok {
            return Err(rs);
        }
        if rec_p.is_null() {
            return Ok(false);
        }
        let rec = unsafe { *rec_p };
        if rec.src_dv_gen != 0
            || rec.src_ndead != 0
            || (rec.link_flags & (SIFT_DERIVED_BATCH_CD | SIFT_DERIVED_SRC_PATCHED)) != 0
        {
            return Ok(false);
        }
        recs.push(PreaggRecSpan {
            rec,
            phys_g0: 0,
            ngrans: desc.ngranules,
        });
        *preagg_bytes_out = rec.part.nbytes;
        return Ok(true);
    }
    let mut g = phys_lo;
    let mut bytes = 0u64;
    while g < phys_hi {
        let mut rec_p: *const CDerivedRecord = ptr::null();
        let rs = unsafe { sift_pg_w4_preagg_gran_rec(stored, desc.part_gen, g, &mut rec_p, err) };
        if rs != SiftStatus::Ok {
            return Err(rs);
        }
        if rec_p.is_null() {
            return Ok(false);
        }
        let rec = unsafe { *rec_p };
        let (mut take, mut step_bytes) = (0u32, 0u64);
        let ok = rec.derived_gen != 0
            && unsafe { sift_pg_w4_preagg_dv_current(rec_p, desc) }
            && rec.src_dv_gen == 0
            && rec.src_ndead == 0
            && (rec.link_flags & (SIFT_DERIVED_BATCH_CD | SIFT_DERIVED_SRC_PATCHED)) == 0
            && recs.len() < SIFT_SCOPE_L1_CAP
            && unsafe {
                sift_rs_f2b_preagg_step_gran(
                    g,
                    phys_hi,
                    desc.ngranules,
                    rec.granule,
                    sift_pg_w4_derived_granule_span(rec_p),
                    rec.part.nbytes,
                    rec.part.ngranules,
                    &mut take,
                    &mut step_bytes,
                )
            };
        if !ok {
            return Ok(false);
        }
        recs.push(PreaggRecSpan {
            rec,
            phys_g0: g,
            ngrans: take,
        });
        bytes += step_bytes;
        g += take;
    }
    *preagg_bytes_out = bytes;
    Ok(!recs.is_empty())
}

/// Replaces `sift_f2s_part_preagg` (`src/col/f2/scope/sibling_preagg.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_part_preagg(
    arg: *mut c_void,
    base_gidx: u32,
    ngranules: u32,
    emit: unsafe extern "C" fn(*mut c_void, *const SiftScopePreaggCellC),
    ctx: *mut c_void,
) -> bool {
    let p_ptr = arg.cast::<CScopeParts>();
    let p = unsafe { &*p_ptr };
    if p.sibling_preagg.is_null()
        || p.view != SIFT_F2S_VIEW_NEW
        || p.excl_leaf >= 0
        || ngranules == 0
    {
        return false;
    }
    let sp = unsafe { &*p.sibling_preagg.cast::<CSiblingPreagg>() };
    if sp.ncands == 0 {
        return false;
    }
    let mut handled = false;
    unsafe {
        pg_rs_call(p.rel, |eb| {
            let (mut s_raw, mut g0) = (ptr::null_mut::<c_void>(), 0u32);
            let rs = sift_pg_over_slot_of(p_ptr.cast(), base_gidx, &mut s_raw, &mut g0, eb);
            if rs != SiftStatus::Ok || s_raw.is_null() {
                return rs;
            }
            let s_ptr = s_raw.cast::<CScopeSlot>();
            let s = &*s_ptr;
            if g0 + ngranules > s.ng {
                return SiftStatus::Ok;
            }
            let phys_lo = s.phys_first + g0;
            let phys_hi = phys_lo + ngranules;
            if phys_hi > s.d.ngranules
                || s.d.level == 0
                || s.d.ndead != 0
                || s.d.dv_blk != INVALID_BLOCK_NUMBER
                || s.d.col_delta_blk != INVALID_BLOCK_NUMBER
                || sift_pg_w4_view_counts_cells(p_ptr, s_ptr)
            {
                return SiftStatus::Ok;
            }
            match slot_leaves_direct_exact(p_ptr, s_ptr, sp, eb) {
                Ok(true) => {}
                Ok(false) => return SiftStatus::Ok,
                Err(st) => return st,
            }
            let whole_part = phys_lo == 0 && phys_hi == s.d.ngranules;
            let base_bytes = if whole_part {
                s.d.nbytes
            } else {
                (s.d.nbytes * u64::from(ngranules)) / u64::from(s.d.ngranules.max(1))
            };
            let sub_nrows = if whole_part {
                s.d.nrows
            } else {
                (s.d.nrows * u64::from(ngranules)) / u64::from(s.d.ngranules.max(1))
            };
            let sc = &*p.sc.cast::<CScopeCfgFull>();
            let mut recs = Vec::with_capacity(SIFT_SCOPE_L1_CAP);
            for i in 0..sp.ncands as usize {
                let cand = &mut *sp.cands.add(i);
                let mut preagg_bytes = 0u64;
                let got = match collect_part_records(
                    &mut cand.stored,
                    &s.d,
                    phys_lo,
                    phys_hi,
                    whole_part,
                    &mut recs,
                    &mut preagg_bytes,
                    eb,
                ) {
                    Ok(v) => v,
                    Err(st) => return st,
                };
                if !got || (base_bytes > 0 && preagg_bytes >= base_bytes) {
                    continue;
                }
                let rs = sift_host_pg_mcxt_reset(sp.read_cx.cast(), eb);
                if rs != SiftStatus::Ok {
                    return rs;
                }
                let old = sift_pg_mcxt_switch(sp.read_cx);
                let mut all_grans: Vec<(*mut SiftScopePreaggCellC, u32)> = Vec::new();
                let mut total_cells = 0u64;
                let mut ok = true;
                let mut err_st = SiftStatus::Ok;
                for rs_rec in &recs {
                    let sliced = sift_pg_w4_derived_is_slice(&rs_rec.rec);
                    let use_rollup = (!whole_part || sliced)
                        && (rs_rec.rec.link_flags & SIFT_DERIVED_PART_PARTIALS) != 0;
                    let (mut ppart, mut pp_ptr) = (ptr::null_mut(), ptr::null_mut::<CPreaggPart>());
                    let rs = sift_pg_w4_preagg_open_part_sec(
                        cand.stored.index,
                        &rs_rec.rec.part,
                        if use_rollup {
                            SEC_PREAGG_ROLLUP
                        } else {
                            SEC_PREAGG
                        },
                        &mut ppart,
                        &mut pp_ptr,
                        eb,
                    );
                    if rs != SiftStatus::Ok {
                        err_st = rs;
                        break;
                    }
                    if pp_ptr.is_null() {
                        ok = false;
                        break;
                    }
                    let pp = &*pp_ptr;
                    let per_gran =
                        cand.stored.granularity == SIFT_PREAGG_GRANULE || sliced || use_rollup;
                    let rg0 = if per_gran {
                        sift_pg_w4_derived_payload_slot(&rs_rec.rec, rs_rec.phys_g0)
                    } else {
                        0
                    };
                    let rg1 = if per_gran {
                        rg0 + rs_rec.ngrans
                    } else {
                        pp.ngranules
                    };
                    let ci = cand.cube as usize;
                    if rg1 > pp.ngranules
                        || ci >= usize::from(pp.ncubes)
                        || !sift_pg_w4_preagg_same_cube(&cand.stored.plan_cubes[ci], &pp.cube[ci])
                    {
                        ok = false;
                        break;
                    }
                    let dmaps = match load_dim_maps(
                        p_ptr,
                        s_ptr,
                        sp,
                        cand.stored.index,
                        ppart,
                        &pp.cube[ci],
                        cand,
                        eb,
                    ) {
                        Ok(Some(dm)) => dm,
                        Ok(None) => {
                            ok = false;
                            break;
                        }
                        Err(st) => {
                            err_st = st;
                            break;
                        }
                    };
                    let dc_ptrs: [*const i64; SIFT_SCOPE_DIMS_CAP] = core::array::from_fn(|d| {
                        if dmaps.code[d].is_empty() {
                            ptr::null()
                        } else {
                            dmaps.code[d].as_ptr()
                        }
                    });
                    let dc_lens: [u32; SIFT_SCOPE_DIMS_CAP] =
                        core::array::from_fn(|d| dmaps.code[d].len() as u32);
                    let cd = &pp.cube[ci];
                    let mut wire = PreaggGranWireFfi {
                        cell_size: sift_pg_w4_pag_cell_size(cd),
                        cd_ndims: u32::from(cd.ndims),
                        cd_nmeasures: u32::from(cd.nmeasures),
                        member_dim: cand.member_dim as u32,
                        time_dim: cand.time_dim.max(0) as u32,
                        key_dim: cand.key_dim.max(0) as u32,
                        map_meas_idx: cand.map_meas_idx,
                        scope_ndims: u32::from(sc.shape.ndims),
                        scope_nmeas: u32::from(sc.shape.nmeas),
                        has_maps: sp.has_maps,
                        has_time: sc.time_leaf >= 0,
                        pad0: [0; 2],
                        time_unit: sc.time_unit,
                        float_meas: sc.shape.float_meas,
                        bin_meas: sc.shape.bin_meas,
                        map_slot_mask: SiftMeasMaskC {
                            w: sp.map_slot_mask.w,
                        },
                        dim_map: cand.dim_map,
                        dim_kinds: core::array::from_fn(|d| sc.dim_desc[d].kind),
                        meas_map: cand.meas_map,
                        meas_from_dim: cand.meas_from_dim,
                    };
                    for g in rg0..rg1 {
                        let mut gran: CPreaggGran = core::mem::zeroed();
                        let rs = sift_pg_w4_preagg_gran_read(
                            cand.stored.index,
                            pp_ptr,
                            cand.cube,
                            g,
                            &mut gran,
                            eb,
                        );
                        if rs != SiftStatus::Ok {
                            err_st = rs;
                            break;
                        }
                        total_cells += u64::from(gran.ncells);
                        let (mut dec_ok, mut cells_p, mut ncells) = (false, ptr::null_mut(), 0u32);
                        if total_cells * 4 > sub_nrows {
                            ok = false;
                            break;
                        }
                        let rs = sift_rs_f2b_preagg_decode_gran(
                            gran.cells,
                            gran.ncells,
                            &mut wire,
                            dc_ptrs.as_ptr(),
                            dc_lens.as_ptr(),
                            if dmaps.key_to_slot.is_empty() {
                                ptr::null()
                            } else {
                                dmaps.key_to_slot.as_ptr()
                            },
                            dmaps.key_to_slot.len() as u32,
                            &mut dec_ok,
                            &mut cells_p,
                            &mut ncells,
                            eb,
                        );
                        if rs != SiftStatus::Ok {
                            err_st = rs;
                            break;
                        }
                        if !dec_ok {
                            ok = false;
                            break;
                        }
                        all_grans.push((cells_p, ncells));
                    }
                    if err_st != SiftStatus::Ok || !ok {
                        break;
                    }
                }
                let _ = sift_pg_mcxt_switch(old);
                if err_st != SiftStatus::Ok {
                    return err_st;
                }
                if !ok {
                    continue;
                }
                for (cells_p, ncells) in all_grans {
                    for c in 0..ncells as usize {
                        emit(ctx, cells_p.add(c));
                    }
                }
                let _ = sift_host_pg_mcxt_reset(sp.read_cx.cast(), eb);
                handled = true;
                return SiftStatus::Ok;
            }
            SiftStatus::Ok
        });
    }
    handled
}
